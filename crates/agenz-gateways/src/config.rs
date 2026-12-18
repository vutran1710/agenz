//! Reading a gateway's resolved `config` map.
//!
//! Values that came from `$env.X` are strings, so booleans and numbers are also
//! accepted in string form (`"true"`, `"300"`).

use agenz_model::{GatewayDecl, GatewayError, Map, Value};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

/// A typed view of one gateway's config.
pub(crate) struct Conf<'a> {
    gateway: &'a str,
    map: &'a Map<String, Value>,
    src: &'a Map<String, Value>,
}

impl<'a> Conf<'a> {
    pub(crate) fn new(decl: &'a GatewayDecl) -> Self {
        Conf { gateway: &decl.name, map: &decl.config, src: &decl.config_src }
    }

    pub(crate) fn err(&self, msg: impl std::fmt::Display) -> GatewayError {
        GatewayError::Config(format!("gateway `{}`: {msg}", self.gateway))
    }

    /// Warn about keys this adapter does not read (likely typos).
    pub(crate) fn warn_unknown(&self, known: &[&str]) {
        let keys: std::collections::BTreeSet<&String> = self.map.keys().chain(self.src.keys()).collect();
        for k in keys {
            if !known.contains(&k.as_str()) {
                tracing::warn!(gateway = self.gateway, key = %k, "unknown gateway config key ignored");
            }
        }
    }

    fn get(&self, key: &str) -> Option<&'a Value> {
        match self.map.get(key) {
            None | Some(Value::Null) => None,
            Some(v) => Some(v),
        }
    }

    /// An optional string. Empty strings count as absent.
    pub(crate) fn str(&self, key: &str) -> Result<Option<String>, GatewayError> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::String(s)) if s.is_empty() => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(Value::Number(n)) => Ok(Some(n.to_string())),
            Some(_) => Err(self.err(format!("config `{key}` must be a string"))),
        }
    }

    /// A required string.
    pub(crate) fn req_str(&self, key: &str) -> Result<String, GatewayError> {
        self.req_str_or(key, None)
    }

    /// A required string whose default is `$env.<var>` (`api_key`): the error says which
    /// variable to set.
    pub(crate) fn req_str_or(&self, key: &str, default_var: Option<&str>) -> Result<String, GatewayError> {
        match self.str(key)? {
            Some(s) => Ok(s),
            None => {
                let hint = match (self.src.get(key), default_var) {
                    (Some(Value::String(s)), _) if s.starts_with("$env.") => format!(" ({} is not set)", &s[5..]),
                    (None, Some(var)) => format!(" (set {var}, or `{key}`)"),
                    _ => String::new(),
                };
                Err(self.err(format!("config `{key}` is required{hint}")))
            }
        }
    }

    pub(crate) fn bool(&self, key: &str) -> Result<Option<bool>, GatewayError> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
                "" => Ok(None),
                "true" | "1" | "yes" => Ok(Some(true)),
                "false" | "0" | "no" => Ok(Some(false)),
                _ => Err(self.err(format!("config `{key}` must be a boolean"))),
            },
            Some(_) => Err(self.err(format!("config `{key}` must be a boolean"))),
        }
    }

    pub(crate) fn u64(&self, key: &str) -> Result<Option<u64>, GatewayError> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Number(n)) => {
                n.as_u64().map(Some).ok_or_else(|| self.err(format!("config `{key}` must be a non-negative integer")))
            }
            Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
            Some(Value::String(s)) => s
                .trim()
                .parse()
                .map(Some)
                .map_err(|_| self.err(format!("config `{key}` must be a non-negative integer"))),
            Some(_) => Err(self.err(format!("config `{key}` must be a non-negative integer"))),
        }
    }

    pub(crate) fn object(&self, key: &str) -> Result<Option<&'a Map<String, Value>>, GatewayError> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Object(m)) => Ok(Some(m)),
            Some(_) => Err(self.err(format!("config `{key}` must be an object"))),
        }
    }

    /// A string or a list of strings, joined with `,`.
    pub(crate) fn str_list(&self, key: &str) -> Result<Option<String>, GatewayError> {
        match self.get(key) {
            Some(Value::Array(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    match it {
                        Value::String(s) => out.push(s.as_str()),
                        _ => return Err(self.err(format!("config `{key}` must be a string or a list of strings"))),
                    }
                }
                Ok(if out.is_empty() { None } else { Some(out.join(",")) })
            }
            _ => self.str(key),
        }
    }

    /// The URL in `key`, or `default`, without a trailing slash.
    pub(crate) fn base_url(&self, key: &str, default: Option<&str>) -> Result<String, GatewayError> {
        let url = match (self.str(key)?, default) {
            (Some(u), _) => u,
            (None, Some(d)) => d.to_string(),
            (None, None) => return Err(self.err(format!("config `{key}` is required"))),
        };
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(self.err(format!("config `{key}` must be an http(s) URL, got `{url}`")));
        }
        Ok(url.trim_end_matches('/').to_string())
    }

    /// Extra headers from an object of scalar values.
    pub(crate) fn headers(&self, key: &str, into: &mut HeaderMap) -> Result<(), GatewayError> {
        let Some(m) = self.object(key)? else { return Ok(()) };
        for (name, v) in m {
            let value = match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Null => continue,
                _ => return Err(self.err(format!("header `{name}` in `{key}` must be a scalar"))),
            };
            self.set_header(into, name, &value, false)?;
        }
        Ok(())
    }

    /// Insert one header, validating its name and value.
    pub(crate) fn set_header(
        &self,
        into: &mut HeaderMap,
        name: &str,
        value: &str,
        sensitive: bool,
    ) -> Result<(), GatewayError> {
        let name =
            HeaderName::from_bytes(name.as_bytes()).map_err(|_| self.err(format!("invalid header name `{name}`")))?;
        let mut value =
            HeaderValue::from_str(value).map_err(|_| self.err(format!("invalid value for header `{name}`")))?;
        value.set_sensitive(sensitive);
        into.insert(name, value);
        Ok(())
    }

    /// `Authorization: Bearer <token>`.
    pub(crate) fn bearer(&self, into: &mut HeaderMap, name: &str, token: &str) -> Result<(), GatewayError> {
        self.set_header(into, name, &format!("Bearer {token}"), true)
    }
}

/// A URL path segment taken from config (`account_id`, `gateway_id`, `provider`).
pub(crate) fn path_segment(conf: &Conf<'_>, key: &str) -> Result<String, GatewayError> {
    let s = conf.req_str(key)?;
    if s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && s != "." && s != ".." {
        Ok(s)
    } else {
        Err(conf.err(format!("config `{key}` must be a plain path segment, got `{s}`")))
    }
}
