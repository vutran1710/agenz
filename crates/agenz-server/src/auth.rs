//! Credentials: API keys (optionally scoped to agents) and JWT bearer tokens verified
//! against the issuer's JWKS (fetched through OIDC discovery or a configured URL, and
//! cached).
//!
//! A request presents `X-API-Key: <key>` or `Authorization: Bearer <key or JWT>`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde_json::{Map, Value};
use tokio::sync::{Mutex, RwLock};

use crate::config::{AuthConfig, JwtConfig};
use crate::error::ServerError;

/// Who is calling, and which agents they may use.
#[derive(Clone, Debug)]
pub struct Principal {
    /// `api-key#<n>`, the JWT `sub`, or `anonymous`.
    pub subject: String,
    /// `None`: every agent.
    pub agents: Option<Arc<Vec<String>>>,
    /// The verified claims, when the caller presented a JWT.
    pub claims: Option<Arc<Map<String, Value>>>,
}

impl Principal {
    pub fn anonymous() -> Self {
        Principal { subject: "anonymous".into(), agents: None, claims: None }
    }

    pub fn allows(&self, agent: &str) -> bool {
        self.agents.as_ref().is_none_or(|a| a.iter().any(|x| x == agent))
    }

    /// A run's `$context`: the request's `context`, with the keys named in
    /// `context_from_token` taken from the caller's JWT claims. For a JWT caller those
    /// keys come only from the token: a claim the token lacks is removed from the
    /// request's context rather than trusted. Callers without a JWT (API keys, an open
    /// server) pass their context as sent.
    pub fn run_context(&self, mut context: Map<String, Value>, from_token: &[String]) -> Map<String, Value> {
        let Some(claims) = &self.claims else { return context };
        for key in from_token {
            match claims.get(key) {
                Some(v) => {
                    context.insert(key.clone(), v.clone());
                }
                None => {
                    context.remove(key);
                }
            }
        }
        context
    }
}

/// Why a request was not authenticated.
#[derive(Clone, Debug, PartialEq)]
pub enum AuthError {
    Missing,
    Invalid(String),
}

struct Key {
    secret: Vec<u8>,
    agents: Option<Arc<Vec<String>>>,
}

/// Checks credentials. Without configuration every request is let through.
pub struct Authenticator {
    keys: Vec<Key>,
    jwt: Option<JwtVerifier>,
    open: bool,
}

/// Constant-time byte comparison (for equal lengths).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

fn looks_like_jwt(t: &str) -> bool {
    let parts: Vec<&str> = t.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

impl Authenticator {
    pub fn from_config(cfg: Option<&AuthConfig>) -> Result<Self, ServerError> {
        let Some(cfg) = cfg else {
            return Ok(Authenticator { keys: vec![], jwt: None, open: true });
        };
        let keys = cfg
            .api_keys
            .keys
            .iter()
            .map(|k| Key { secret: k.key.as_bytes().to_vec(), agents: k.agents.clone().map(Arc::new) })
            .collect();
        let jwt = cfg.jwt.as_ref().map(JwtVerifier::new).transpose()?;
        Ok(Authenticator { keys, jwt, open: false })
    }

    /// No credentials are configured: every route is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn has_api_keys(&self) -> bool {
        !self.keys.is_empty()
    }

    pub fn jwt_issuer(&self) -> Option<&str> {
        self.jwt.as_ref().map(|j| j.cfg.issuer.as_str())
    }

    /// Check the `Authorization` and `X-API-Key` header values of a request.
    pub async fn authenticate(
        &self,
        authorization: Option<&str>,
        api_key: Option<&str>,
    ) -> Result<Principal, AuthError> {
        if self.open {
            return Ok(Principal::anonymous());
        }
        if let Some(k) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
            return self.check_key(k).ok_or_else(|| AuthError::Invalid("unknown API key".into()));
        }
        let Some(auth) = authorization.map(str::trim).filter(|a| !a.is_empty()) else {
            return Err(AuthError::Missing);
        };
        let token = match auth.split_once(' ') {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("bearer") => rest.trim(),
            _ => return Err(AuthError::Invalid("expected `Authorization: Bearer <token>`".into())),
        };
        if let Some(p) = self.check_key(token) {
            return Ok(p);
        }
        match &self.jwt {
            Some(j) if looks_like_jwt(token) => j.verify(token).await.map_err(AuthError::Invalid),
            Some(_) => Err(AuthError::Invalid("the bearer token is neither a known API key nor a JWT".into())),
            None => Err(AuthError::Invalid("unknown API key".into())),
        }
    }

    fn check_key(&self, presented: &str) -> Option<Principal> {
        let mut found = None;
        for (i, k) in self.keys.iter().enumerate() {
            // Compare against every key so timing does not reveal which one matched.
            if ct_eq(&k.secret, presented.as_bytes()) && found.is_none() {
                found = Some(Principal { subject: format!("api-key#{i}"), agents: k.agents.clone(), claims: None });
            }
        }
        found
    }
}

struct CachedKeys {
    set: JwkSet,
    fetched: Instant,
}

/// Verifies JWTs: signature (JWKS), `iss`, `aud`, `exp`/`nbf`.
struct JwtVerifier {
    cfg: JwtConfig,
    algorithms: Vec<Algorithm>,
    http: reqwest::Client,
    cache: RwLock<Option<CachedKeys>>,
    /// Serializes refreshes; holds the time of the last attempt.
    refresh: Mutex<Option<Instant>>,
}

const DEFAULT_ALGS: [Algorithm; 9] = [
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
];

/// Minimum time between two JWKS fetches triggered by an unknown `kid`.
const MIN_REFRESH: Duration = Duration::from_secs(30);

impl JwtVerifier {
    fn new(cfg: &JwtConfig) -> Result<Self, ServerError> {
        let algorithms = if cfg.algorithms.is_empty() {
            DEFAULT_ALGS.to_vec()
        } else {
            cfg.algorithms
                .iter()
                .map(|a| {
                    a.trim()
                        .parse::<Algorithm>()
                        .map_err(|_| ServerError::Config(format!("auth.jwt.algorithms: unknown algorithm `{a}`")))
                })
                .collect::<Result<Vec<_>, _>>()?
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| ServerError::Config(format!("auth.jwt: cannot build the HTTP client: {e}")))?;
        Ok(JwtVerifier { cfg: cfg.clone(), algorithms, http, cache: RwLock::new(None), refresh: Mutex::new(None) })
    }

    async fn verify(&self, token: &str) -> Result<Principal, String> {
        let header = jsonwebtoken::decode_header(token).map_err(|e| format!("invalid JWT: {e}"))?;
        if !self.algorithms.contains(&header.alg) {
            return Err(format!("JWT algorithm {:?} is not accepted", header.alg));
        }
        let key = self.key_for(header.kid.as_deref(), header.alg).await?;
        let mut v = Validation::new(header.alg);
        v.algorithms = vec![header.alg];
        v.set_issuer(&[self.cfg.issuer.as_str()]);
        v.set_audience(&self.cfg.audience.0);
        v.leeway = self.cfg.leeway.duration().as_secs();
        v.required_spec_claims = HashSet::from(["exp".to_string(), "iss".to_string(), "aud".to_string()]);
        let data =
            jsonwebtoken::decode::<Map<String, Value>>(token, &key, &v).map_err(|e| format!("invalid JWT: {e}"))?;
        let claims = data.claims;
        let subject = claims.get("sub").and_then(Value::as_str).unwrap_or("jwt").to_string();
        let agents = self.cfg.agents_claim.as_ref().and_then(|c| claims.get(c)).map(|v| {
            let list: Vec<String> = match v {
                Value::Array(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                Value::String(s) => s.split_whitespace().map(str::to_string).collect(),
                _ => vec![],
            };
            Arc::new(list)
        });
        Ok(Principal { subject, agents, claims: Some(Arc::new(claims)) })
    }

    async fn key_for(&self, kid: Option<&str>, alg: Algorithm) -> Result<DecodingKey, String> {
        let ttl = self.cfg.jwks_cache.duration();
        {
            let cache = self.cache.read().await;
            if let Some(c) = cache.as_ref()
                && c.fetched.elapsed() < ttl
                && let Some(k) = pick(&c.set, kid, alg)
            {
                return k;
            }
        }
        // Unknown kid or stale keys: refresh, at most once per MIN_REFRESH unless stale.
        let mut last = self.refresh.lock().await;
        let stale = self.cache.read().await.as_ref().is_none_or(|c| c.fetched.elapsed() >= ttl);
        let may_fetch = stale || last.is_none_or(|t| t.elapsed() >= MIN_REFRESH);
        if may_fetch {
            *last = Some(Instant::now());
            match self.fetch().await {
                Ok(set) => *self.cache.write().await = Some(CachedKeys { set, fetched: Instant::now() }),
                Err(e) => {
                    tracing::warn!(error = %e, "could not fetch the JWKS");
                    if self.cache.read().await.is_none() {
                        return Err(format!("cannot verify the JWT: {e}"));
                    }
                }
            }
        }
        let cache = self.cache.read().await;
        match cache.as_ref().and_then(|c| pick(&c.set, kid, alg)) {
            Some(k) => k,
            None => Err(match kid {
                Some(k) => format!("no signing key `{k}` in the issuer's JWKS"),
                None => "no suitable signing key in the issuer's JWKS".to_string(),
            }),
        }
    }

    async fn fetch(&self) -> Result<JwkSet, String> {
        let url = match &self.cfg.jwks_url {
            Some(u) => u.clone(),
            None => {
                let disco = format!("{}/.well-known/openid-configuration", self.cfg.issuer.trim_end_matches('/'));
                let doc: Value = self.get_json(&disco).await?;
                doc.get("jwks_uri")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("{disco} has no jwks_uri"))?
                    .to_string()
            }
        };
        let v = self.get_json(&url).await?;
        serde_json::from_value(v).map_err(|e| format!("{url} is not a JWKS: {e}"))
    }

    async fn get_json(&self, url: &str) -> Result<Value, String> {
        let resp = self.http.get(url).send().await.map_err(|e| format!("GET {url}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("GET {url}: HTTP {}", resp.status()));
        }
        resp.json::<Value>().await.map_err(|e| format!("GET {url}: {e}"))
    }
}

fn pick(set: &JwkSet, kid: Option<&str>, alg: Algorithm) -> Option<Result<DecodingKey, String>> {
    let jwk = match kid {
        Some(k) => set.find(k)?,
        None => set.keys.iter().find(|k| {
            k.common.key_algorithm.is_none_or(|ka| ka.to_string() == format!("{alg:?}"))
                && DecodingKey::from_jwk(k).is_ok_and(|d| d.family().algorithms().contains(&alg))
        })?,
    };
    Some(DecodingKey::from_jwk(jwk).map_err(|e| format!("unusable signing key in the JWKS: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ApiKey, ApiKeys};
    use rstest::rstest;
    use serde_json::json;

    fn auth() -> Authenticator {
        let keys = vec![
            ApiKey { key: "k1".into(), agents: None },
            ApiKey { key: "k2".into(), agents: Some(vec!["x".into()]) },
        ];
        let cfg = AuthConfig { api_keys: ApiKeys { configured: true, keys }, jwt: None, public_agent_cards: false };
        Authenticator::from_config(Some(&cfg)).unwrap()
    }

    #[derive(Debug)]
    enum Want {
        All,
        Only(&'static str),
        Missing,
        Invalid,
    }

    #[rstest]
    #[case::nothing(None, None, Want::Missing)]
    #[case::empty_header(Some("  "), None, Want::Missing)]
    #[case::bearer_key(Some("Bearer k1"), None, Want::All)]
    #[case::bearer_lowercase(Some("bearer k1"), None, Want::All)]
    #[case::x_api_key(None, Some("k1"), Want::All)]
    #[case::scoped_key(None, Some("k2"), Want::Only("x"))]
    #[case::x_api_key_wins(Some("Bearer nope"), Some("k2"), Want::Only("x"))]
    #[case::unknown_key(Some("Bearer nope"), None, Want::Invalid)]
    #[case::unknown_x_api_key(None, Some("nope"), Want::Invalid)]
    #[case::basic_scheme(Some("Basic k1"), None, Want::Invalid)]
    #[case::jwt_without_jwt_config(Some("Bearer aaa.bbb.ccc"), None, Want::Invalid)]
    #[tokio::test]
    async fn credentials(#[case] authorization: Option<&str>, #[case] key: Option<&str>, #[case] want: Want) {
        let got = auth().authenticate(authorization, key).await;
        match (want, got) {
            (Want::All, Ok(p)) => assert!(p.allows("x") && p.allows("y")),
            (Want::Only(a), Ok(p)) => assert!(p.allows(a) && !p.allows("other")),
            (Want::Missing, Err(AuthError::Missing)) | (Want::Invalid, Err(AuthError::Invalid(_))) => {}
            (w, g) => panic!("want {w:?}, got {g:?}"),
        }
    }

    #[tokio::test]
    async fn open_without_config() {
        let a = Authenticator::from_config(None).unwrap();
        assert!(a.is_open());
        assert!(a.authenticate(None, None).await.unwrap().allows("anything"));
    }

    fn ctx(v: serde_json::Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[rstest]
    #[case::no_jwt_keeps_the_request(None, json!({"sub": "spoof", "a": 1}), json!({"sub": "spoof", "a": 1}))]
    #[case::claims_win(Some(json!({"sub": "u1", "email": "u@x"})), json!({"sub": "spoof", "a": 1}), json!({"sub": "u1", "email": "u@x", "a": 1}))]
    #[case::missing_claim_is_not_trusted(Some(json!({"sub": "u1"})), json!({"email": "spoof"}), json!({"sub": "u1"}))]
    #[case::other_claims_stay_out(Some(json!({"sub": "u1", "role": "admin"})), json!({}), json!({"sub": "u1"}))]
    fn run_context(#[case] claims: Option<Value>, #[case] request: Value, #[case] want: Value) {
        let p = Principal { claims: claims.map(|c| Arc::new(ctx(c))), ..Principal::anonymous() };
        let got = p.run_context(ctx(request), &["sub".to_string(), "email".to_string()]);
        assert_eq!(Value::Object(got), want);
    }

    #[rstest]
    #[case::jwt("eyJh.eyJz.sig-_x", true)]
    #[case::plain_key("k1", false)]
    #[case::two_parts("a.b", false)]
    #[case::empty_part("a..c", false)]
    #[case::bad_chars("a.b+c.d", false)]
    fn jwt_shape(#[case] token: &str, #[case] want: bool) {
        assert_eq!(looks_like_jwt(token), want);
    }

    #[rstest]
    #[case::same(b"abc", b"abc", true)]
    #[case::differs(b"abc", b"abd", false)]
    #[case::length(b"abc", b"ab", false)]
    fn constant_time_eq(#[case] a: &[u8], #[case] b: &[u8], #[case] want: bool) {
        assert_eq!(ct_eq(a, b), want);
    }
}
