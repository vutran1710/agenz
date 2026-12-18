//! HTTP targets written like the keyword arguments of Python's `requests`: `url` plus
//! [`REQUEST_OPTIONS`]. Shared by `http` tools (agent file and `provide:`), `provide:`
//! handlers and the `http` channel for people.

use std::time::Duration;

use agenz_model::{Dur, HostError, Map, Value};
use agenz_ports::Cx;
use reqwest::header::{CONTENT_TYPE, COOKIE, HeaderMap, HeaderValue};
use reqwest::{Method, StatusCode, Url};

use crate::http::{add_query, header_map, parse_url, request_headers, status_error, transport_error};
use crate::retry::Failure;

/// What an HTTP target takes besides `url`.
pub const REQUEST_OPTIONS: &[&str] =
    &["method", "params", "headers", "cookies", "auth", "timeout", "allow_redirects", "verify", "cert", "proxies"];

/// `requests` arguments that do not apply: the body is always the input (or question).
const BODY_OPTIONS: &[&str] = &["data", "json", "files"];

/// A checked HTTP target.
#[derive(Debug)]
pub(crate) struct Request {
    /// Its own client when the config sets connection options (`allow_redirects`,
    /// `verify`, `cert`, `proxies`, a connect timeout); else the shared one.
    client: Option<reqwest::Client>,
    /// With `params` appended.
    pub url: Url,
    pub method: Method,
    headers: HeaderMap,
    auth: Option<(String, Option<String>)>,
    /// One attempt, connect and read together.
    pub timeout: Option<Duration>,
}

/// The config as a mapping: `http: <url>` is `{url: <url>}`.
pub(crate) fn options(config: &Value) -> Result<Map<String, Value>, String> {
    match config {
        Value::Object(o) => Ok(o.clone()),
        Value::String(u) => Ok([("url".to_string(), Value::String(u.clone()))].into_iter().collect()),
        _ => Err("expected a URL, or a mapping of request options with a `url`".into()),
    }
}

/// A scalar config value as text (`params` values may be numbers or booleans).
fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn string_map(v: &Value, what: &str, errors: &mut Vec<String>) -> Vec<(String, String)> {
    let Value::Object(o) = v else {
        errors.push(format!("`{what}` must be a mapping"));
        return vec![];
    };
    let mut out = vec![];
    for (k, v) in o {
        match scalar(v) {
            Some(s) => out.push((k.clone(), s)),
            None => errors.push(format!("`{what}.{k}` must be a string, number or boolean")),
        }
    }
    out
}

/// Seconds, or a duration like `30s`.
pub(crate) fn duration(v: &Value) -> Result<Duration, String> {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(secs) if secs > 0.0 && secs.is_finite() => Ok(Duration::from_secs_f64(secs)),
            _ => Err(format!("`{n}` is not a positive number of seconds")),
        },
        Value::String(s) => Dur::parse(s).map(|d| d.duration()),
        _ => Err("expected seconds or a duration like `30s`".into()),
    }
}

fn read_file(path: &str, what: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("`{what}`: cannot read `{path}`: {e}"))
}

impl Request {
    /// Read `url` and [`REQUEST_OPTIONS`] from `o`. Keys in `extra` are the caller's to
    /// read; any other key is reported. Every problem goes to `errors`; `None` when
    /// there was one.
    pub fn parse(o: &Map<String, Value>, extra: &[&str], errors: &mut Vec<String>) -> Option<Request> {
        let before = errors.len();
        for k in o.keys() {
            let k = k.as_str();
            if k == "url" || REQUEST_OPTIONS.contains(&k) || extra.contains(&k) {
                continue;
            }
            if BODY_OPTIONS.contains(&k) {
                errors.push(format!("`{k}` is not taken: the request body is always the input"));
            } else {
                let mut known = vec!["url"];
                known.extend(REQUEST_OPTIONS);
                known.extend(extra);
                errors.push(format!("unknown option `{k}` (it takes {})", known.join(", ")));
            }
        }
        let url = match o.get("url") {
            Some(Value::String(u)) => parse_url(u).map_err(|e| errors.push(e)).ok(),
            Some(_) => {
                errors.push("`url` must be a string".into());
                None
            }
            None => {
                errors.push("`url` is required".into());
                None
            }
        };
        let method = match o.get("method") {
            None => Method::POST,
            Some(Value::String(m)) => {
                Method::from_bytes(m.trim().to_ascii_uppercase().as_bytes()).unwrap_or_else(|_| {
                    errors.push(format!("`{m}` is not an HTTP method"));
                    Method::POST
                })
            }
            Some(_) => {
                errors.push("`method` must be a string".into());
                Method::POST
            }
        };
        let mut pairs: Vec<(String, String)> = match o.get("headers") {
            None => vec![],
            Some(v) => string_map(v, "headers", errors),
        };
        if let Some(v) = o.get("cookies") {
            let cookies = string_map(v, "cookies", errors);
            if !cookies.is_empty() {
                let line = cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
                pairs.push((COOKIE.as_str().to_string(), line));
            }
        }
        let headers = header_map(&pairs.into_iter().collect()).unwrap_or_else(|e| {
            errors.push(e);
            HeaderMap::new()
        });
        let params = o.get("params").map(|v| string_map(v, "params", errors)).unwrap_or_default();
        let auth = match o.get("auth") {
            None => None,
            Some(Value::Array(a)) => match a.as_slice() {
                [Value::String(u)] => Some((u.clone(), None)),
                [Value::String(u), Value::String(p)] => Some((u.clone(), Some(p.clone()))),
                _ => {
                    errors.push("`auth` must be `[user, password]`".into());
                    None
                }
            },
            Some(_) => {
                errors.push("`auth` must be `[user, password]` (other schemes go in `headers`)".into());
                None
            }
        };
        let (timeout, connect) = match o.get("timeout") {
            None => (None, None),
            Some(Value::Array(a)) if a.len() == 2 => match (duration(&a[0]), duration(&a[1])) {
                (Ok(c), Ok(r)) => (Some(c + r), Some(c)),
                (Err(e), _) | (_, Err(e)) => {
                    errors.push(format!("`timeout`: {e}"));
                    (None, None)
                }
            },
            Some(v) => match duration(v) {
                Ok(t) => (Some(t), None),
                Err(e) => {
                    errors.push(format!("`timeout`: {e} (or `[connect, read]`)"));
                    (None, None)
                }
            },
        };

        // Connection options: a client of its own.
        let mut builder = reqwest::Client::builder().user_agent(concat!("agenz/", env!("CARGO_PKG_VERSION")));
        let mut own = false;
        if let Some(c) = connect {
            builder = builder.connect_timeout(c);
            own = true;
        }
        match o.get("allow_redirects") {
            None | Some(Value::Bool(true)) => {}
            Some(Value::Bool(false)) => {
                builder = builder.redirect(reqwest::redirect::Policy::none());
                own = true;
            }
            Some(_) => errors.push("`allow_redirects` must be true or false".into()),
        }
        match o.get("verify") {
            None | Some(Value::Bool(true)) => {}
            Some(Value::Bool(false)) => {
                builder = builder.tls_danger_accept_invalid_certs(true);
                own = true;
            }
            Some(Value::String(path)) => {
                match read_file(path, "verify").and_then(|pem| {
                    reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| format!("`verify`: `{path}`: {e}"))
                }) {
                    Ok(certs) => {
                        for c in certs {
                            builder = builder.add_root_certificate(c);
                        }
                        own = true;
                    }
                    Err(e) => errors.push(e),
                }
            }
            Some(_) => errors.push("`verify` must be true, false or the path of a CA bundle".into()),
        }
        if let Some(v) = o.get("cert") {
            let pem = match v {
                Value::String(path) => read_file(path, "cert"),
                Value::Array(a) => match a.as_slice() {
                    // A certificate and its key: one PEM for the identity.
                    [Value::String(cert), Value::String(key)] => read_file(cert, "cert").and_then(|mut pem| {
                        pem.push(b'\n');
                        pem.extend(read_file(key, "cert")?);
                        Ok(pem)
                    }),
                    _ => Err("`cert` must be a path, or `[cert, key]` paths".into()),
                },
                _ => Err("`cert` must be a path, or `[cert, key]` paths".into()),
            };
            match pem.and_then(|p| reqwest::Identity::from_pem(&p).map_err(|e| format!("`cert`: {e}"))) {
                Ok(id) => {
                    builder = builder.identity(id);
                    own = true;
                }
                Err(e) => errors.push(e),
            }
        }
        if let Some(v) = o.get("proxies") {
            for (scheme, proxy) in string_map(v, "proxies", errors) {
                let p = match scheme.as_str() {
                    "http" => reqwest::Proxy::http(&proxy),
                    "https" => reqwest::Proxy::https(&proxy),
                    "all" => reqwest::Proxy::all(&proxy),
                    other => {
                        errors.push(format!("`proxies.{other}`: the keys are http, https and all"));
                        continue;
                    }
                };
                match p {
                    Ok(p) => {
                        builder = builder.proxy(p);
                        own = true;
                    }
                    Err(e) => errors.push(format!("`proxies.{scheme}`: {e}")),
                }
            }
        }
        let client = if own {
            match builder.build() {
                Ok(c) => Some(c),
                Err(e) => {
                    errors.push(format!("could not build the HTTP client: {e}"));
                    None
                }
            }
        } else {
            None
        };
        let mut url = url?;
        if errors.len() > before {
            return None;
        }
        if !params.is_empty() {
            url.query_pairs_mut().extend_pairs(&params);
        }
        Some(Request { client, url, method, headers, auth, timeout })
    }

    /// The request with `body` as JSON, the configured headers and the run context.
    pub fn json(&self, shared: &reqwest::Client, body: &impl serde::Serialize, cx: &Cx) -> reqwest::RequestBuilder {
        let mut headers = request_headers(&self.headers, cx, "application/json");
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        self.builder(shared, self.url.clone()).headers(headers).json(body)
    }

    /// The request for a tool's input: a JSON body, or for `GET` the input's top-level
    /// scalars as the query string.
    pub fn input(
        &self,
        shared: &reqwest::Client,
        input: &Value,
        cx: &Cx,
        what: &str,
    ) -> Result<reqwest::RequestBuilder, HostError> {
        if self.method != Method::GET {
            return Ok(self.json(shared, input, cx));
        }
        let mut url = self.url.clone();
        add_query(&mut url, input, what)?;
        Ok(self.builder(shared, url).headers(request_headers(&self.headers, cx, "application/json")))
    }

    fn builder(&self, shared: &reqwest::Client, url: Url) -> reqwest::RequestBuilder {
        let client = self.client.as_ref().unwrap_or(shared);
        let mut req = client.request(self.method.clone(), url);
        if let Some((user, password)) = &self.auth {
            req = req.basic_auth(user, password.as_ref());
        }
        req
    }
}

/// Whether a failed status is worth another attempt: 408, 429 and 5xx.
pub(crate) fn retryable_status(status: StatusCode) -> bool {
    status == StatusCode::REQUEST_TIMEOUT || status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

/// Send `req` and read a 2xx body as the result: JSON when it parses, else text; an
/// empty body is `null`. Transport errors, 408, 429 and 5xx are worth another attempt;
/// any other status is final.
pub(crate) async fn send_for_result(what: &str, req: reqwest::RequestBuilder) -> Result<Value, Failure> {
    let resp = req.send().await.map_err(|e| Failure::Retry(transport_error(what, e)))?;
    let status = resp.status();
    let body = resp.bytes().await.map_err(|e| Failure::Retry(transport_error(what, e)))?;
    if !status.is_success() {
        let e = status_error(what, status, &body);
        return Err(if retryable_status(status) { Failure::Retry(e) } else { Failure::Final(e) });
    }
    Ok(body_value(&body))
}

/// A body as a result value: JSON when it parses, else text; empty is `null`.
pub(crate) fn body_value(body: &[u8]) -> Value {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Value::Null;
    }
    serde_json::from_slice(body).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(body).into_owned()))
}
