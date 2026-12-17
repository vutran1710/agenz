//! Authentication: API keys (Bearer or X-API-Key), keys scoped to agents, JWTs
//! verified against a JWKS, and the open (no auth) mode.

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use common::*;
use rstest::rstest;
use serde_json::json;

#[derive(Clone, Copy, Debug)]
enum Cred {
    None,
    Bearer(&'static str),
    XApiKey(&'static str),
    Basic,
}

fn req(method: &str, uri: &str, cred: Cred) -> Request<Body> {
    let body = if method == "POST" {
        if uri.starts_with("/a2a/") {
            json!({"jsonrpc": "2.0", "id": 1, "method": "GetTask", "params": {"id": "x"}})
        } else if uri.starts_with("/agui/") {
            json!({"threadId": "t", "runId": "r", "messages": [], "forwardedProps": {"input": {"name": "x"}}})
        } else {
            json!({"input": {"name": "x"}})
        }
    } else {
        serde_json::Value::Null
    };
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("a2a-version", "1.0");
    b = match cred {
        Cred::None => b,
        Cred::Bearer(k) => b.header("authorization", format!("Bearer {k}")),
        Cred::XApiKey(k) => b.header("x-api-key", k),
        Cred::Basic => b.header("authorization", "Basic dXNlcjpwYXNz"),
    };
    b.body(if body.is_null() { Body::empty() } else { Body::from(body.to_string()) }).unwrap()
}

/// Every protected route group, for the greet agent (which the scoped key may use) and
/// the approve agent (which it may not).
const ROUTES: &[(&str, &str)] = &[
    ("GET", "/v1/agents"),
    ("GET", "/v1/agents/AGENT"),
    ("POST", "/v1/agents/AGENT/runs"),
    ("GET", "/metrics"),
    ("GET", "/openapi.json"),
    ("POST", "/agui/AGENT"),
    ("POST", "/a2a/AGENT"),
    ("GET", "/a2a/AGENT/.well-known/agent-card.json"),
];

#[rstest]
#[case::no_credential(Cred::None, 401)]
#[case::wrong_bearer(Cred::Bearer("wrong"), 401)]
#[case::wrong_x_api_key(Cred::XApiKey("wrong"), 401)]
#[case::basic_scheme(Cred::Basic, 401)]
#[case::bad_jwt(Cred::Bearer("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0.c2ln"), 401)]
#[tokio::test]
async fn rejected_everywhere(#[case] cred: Cred, #[case] status: u16) {
    let h = harness(&["greet", "approve"], "").await;
    for (method, path) in ROUTES {
        let r = send(&h.router, req(method, &path.replace("AGENT", "greet"), cred)).await;
        let p = r.assert_problem(status, "unauthorized");
        assert!(r.header("www-authenticate").unwrap().starts_with("Bearer"), "{method} {path}: {p}");
    }
}

#[rstest]
#[case::bearer(Cred::Bearer(KEY))]
#[case::x_api_key(Cred::XApiKey(KEY))]
#[case::scoped_bearer(Cred::Bearer(GREET_ONLY))]
#[case::scoped_x_api_key(Cred::XApiKey(GREET_ONLY))]
#[tokio::test]
async fn accepted_for_allowed_agents(#[case] cred: Cred) {
    let h = harness(&["greet", "approve"], "").await;
    for (method, path) in ROUTES {
        let r = send(&h.router, req(method, &path.replace("AGENT", "greet"), cred)).await;
        assert!(r.status.is_success(), "{method} {path} with {cred:?}: {} {}", r.status, r.text());
    }
}

#[rstest]
#[case::describe("GET", "/v1/agents/approve", 403)]
#[case::start("POST", "/v1/agents/approve/runs", 403)]
#[case::agui("POST", "/agui/approve", 403)]
#[case::a2a("POST", "/a2a/approve", 403)]
#[case::card("GET", "/a2a/approve/.well-known/agent-card.json", 403)]
#[tokio::test]
async fn scoped_key_is_limited_to_its_agents(#[case] method: &str, #[case] path: &str, #[case] status: u16) {
    let h = harness(&["greet", "approve"], "").await;
    send(&h.router, req(method, path, Cred::Bearer(GREET_ONLY))).await.assert_problem(status, "forbidden");
    // The list only shows what the key may use.
    let list = send(&h.router, req("GET", "/v1/agents", Cred::Bearer(GREET_ONLY))).await.json();
    assert_eq!(list["agents"].as_array().unwrap().len(), 1);
    assert_eq!(list["agents"][0]["name"], "greet");
}

#[tokio::test]
async fn scoped_key_cannot_see_other_agents_runs() {
    let h = harness(&["greet", "approve"], "").await;
    let r = h.run("approve", json!({"item": "x"})).await;
    let id = r["run_id"].as_str().unwrap();
    for (method, path) in [
        ("GET", format!("/v1/runs/{id}")),
        ("GET", format!("/v1/runs/{id}/events")),
        ("POST", format!("/v1/runs/{id}/cancel")),
    ] {
        let mut rq = req(method, &path, Cred::Bearer(GREET_ONLY));
        if method == "POST" {
            *rq.body_mut() = Body::from("{}");
        }
        send(&h.router, rq).await.assert_problem(404, "run-not-found");
    }
}

#[tokio::test]
async fn health_needs_no_key() {
    let h = harness(&["greet"], "").await;
    for p in ["/healthz", "/readyz"] {
        assert_eq!(send(&h.router, req("GET", p, Cred::None)).await.status, StatusCode::OK);
    }
}

#[tokio::test]
async fn public_agent_cards() {
    let h = harness(&["greet"], &format!("auth: {{ api_keys: [{KEY}], public_agent_cards: true }}\n")).await;
    let r = send(&h.router, req("GET", "/a2a/greet/.well-known/agent-card.json", Cred::None)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["securitySchemes"]["apiKey"]["apiKeySecurityScheme"]["name"], "X-API-Key");
    send(&h.router, req("GET", "/v1/agents", Cred::None)).await.assert_problem(401, "unauthorized");
}

#[tokio::test]
async fn open_server_allows_everything() {
    let tools = Tools::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(&dir, &["greet"], &tools, "");
    // Drop the harness's auth block: no auth configured at all.
    let src = std::fs::read_to_string(&path).unwrap();
    let start = src.find("auth:").unwrap();
    let end = src.find("tools:").unwrap();
    let src = format!("{}{}", &src[..start], &src[end..]);
    let cfg = agenz_server::ServerConfig::from_yaml(&src, dir.path(), &|_| None).unwrap();
    let router = agenz_server::build(cfg).await.unwrap().router();
    let r = send(&router, req("POST", "/v1/agents/greet/runs", Cred::None)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = send(&router, req("GET", "/a2a/greet/.well-known/agent-card.json", Cred::Bearer("anything"))).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.json().get("securitySchemes").is_none());
}

#[tokio::test]
async fn keys_from_env_csv() {
    let tools = Tools::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(&dir, &["greet"], &tools, "auth: { api_keys: $env.KEYS }\n");
    let src = std::fs::read_to_string(&path).unwrap();
    let cfg =
        agenz_server::ServerConfig::from_yaml(&src, dir.path(), &|k| (k == "KEYS").then(|| "a1, b2".to_string()))
            .unwrap();
    let server = agenz_server::build(cfg).await.unwrap();
    let router = server.router();
    for (cred, ok) in [(Cred::Bearer("a1"), true), (Cred::XApiKey("b2"), true), (Cred::Bearer("a1, b2"), false)] {
        let r = send(&router, req("GET", "/v1/agents", cred)).await;
        assert_eq!(r.status.is_success(), ok, "{cred:?}");
    }
}

// --- JWT ---------------------------------------------------------------------------

const SECRET: &[u8] = b"a-test-secret-of-at-least-32-bytes!!";

fn b64url(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// Serves an OIDC discovery document and a JWKS with one HS256 key.
async fn issuer() -> String {
    let app = Router::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let b = base.clone();
    let app = app
        .route(
            "/.well-known/openid-configuration",
            get(move || async move { axum::Json(json!({"issuer": b, "jwks_uri": format!("{b}/jwks")})) }),
        )
        .route(
            "/jwks",
            get(|| async {
                axum::Json(json!({"keys": [{"kty": "oct", "kid": "k1", "alg": "HS256", "k": b64url(SECRET)}]}))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn token(iss: &str, aud: &str, exp_offset: i64, kid: &str, agents: Option<Vec<&str>>) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let mut claims = json!({"sub": "user-1", "iss": iss, "aud": aud, "exp": now + exp_offset, "iat": now});
    if let Some(a) = agents {
        claims["agents"] = json!(a);
    }
    let header =
        jsonwebtoken::Header { kid: Some(kid.into()), ..jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256) };
    jsonwebtoken::encode(&header, &claims, &jsonwebtoken::EncodingKey::from_secret(SECRET)).unwrap()
}

#[derive(Debug)]
enum Tok {
    Good,
    Expired,
    WrongAudience,
    WrongIssuer,
    UnknownKid,
    ScopedToApprove,
}

#[rstest]
#[case::valid(Tok::Good, 200)]
#[case::expired(Tok::Expired, 401)]
#[case::wrong_audience(Tok::WrongAudience, 401)]
#[case::wrong_issuer(Tok::WrongIssuer, 401)]
#[case::unknown_kid(Tok::UnknownKid, 401)]
#[case::claim_scoped_elsewhere(Tok::ScopedToApprove, 403)]
#[tokio::test]
async fn jwt_via_oidc_discovery(#[case] t: Tok, #[case] status: u16) {
    let iss = issuer().await;
    let h = harness(
        &["greet", "approve"],
        &format!(
            "auth:\n  jwt: {{ issuer: \"{iss}\", audience: agenz, algorithms: [HS256], agents_claim: agents }}\n"
        ),
    )
    .await;
    let jwt = match t {
        Tok::Good => token(&iss, "agenz", 300, "k1", None),
        Tok::Expired => token(&iss, "agenz", -600, "k1", None),
        Tok::WrongAudience => token(&iss, "other", 300, "k1", None),
        Tok::WrongIssuer => token("https://evil.example", "agenz", 300, "k1", None),
        Tok::UnknownKid => token(&iss, "agenz", 300, "nope", None),
        Tok::ScopedToApprove => token(&iss, "agenz", 300, "k1", Some(vec!["approve"])),
    };
    let r = h.call("GET", "/v1/agents/greet", Some(&jwt), None).await;
    assert_eq!(r.status.as_u16(), status, "{t:?}: {}", r.text());
}

#[tokio::test]
async fn jwt_with_explicit_jwks_url_and_api_keys_side_by_side() {
    let iss = issuer().await;
    let h = harness(
        &["greet"],
        &format!("auth:\n  api_keys: [{KEY}]\n  jwt: {{ issuer: \"https://login.example\", audience: [x, agenz], jwks_url: \"{iss}/jwks\", algorithms: [HS256] }}\n"),
    )
    .await;
    let jwt = token("https://login.example", "agenz", 300, "k1", None);
    assert_eq!(h.call("GET", "/v1/agents", Some(&jwt), None).await.status, StatusCode::OK);
    assert_eq!(h.call("GET", "/v1/agents", Some(KEY), None).await.status, StatusCode::OK);
    let card = h.get("/a2a/greet/.well-known/agent-card.json").await.json();
    assert!(card["securitySchemes"]["apiKey"].is_object() && card["securitySchemes"]["oidc"].is_object(), "{card}");
}
