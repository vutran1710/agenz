//! `openrouter`: an OpenAI-compatible preset for `https://openrouter.ai/api/v1`.
//!
//! Config:
//!
//! | key | | |
//! |---|---|---|
//! | `api_key` | required | `Authorization: Bearer …` |
//! | `url` | default `https://openrouter.ai/api/v1` | |
//! | `app_url` | optional | `HTTP-Referer` attribution header |
//! | `app_title` | optional | `X-OpenRouter-Title` attribution header |
//! | `app_categories` | optional | string or list, `X-OpenRouter-Categories` |
//! | `require_parameters` | default `true` | with tools or a response format, send `provider.require_parameters: true` so OpenRouter routes only to endpoints that honor them (it silently drops unsupported parameters otherwise) |
//! | `headers` | optional | object of extra headers |
//!
//! OpenRouter always reports usage including `usage.cost` (credits ≈ USD), read into
//! `Usage.cost_usd`; the deprecated `usage.include` / `stream_options` are not sent.
//! `: OPENROUTER PROCESSING` keep-alive comments are skipped by the SSE parser, and
//! errors inside 200 bodies or stream chunks become [`GatewayError`]s.
//!
//! Capabilities come from a static table; [`OpenRouterAdapter::refresh_model_caps`]
//! loads them from `GET /models` instead.

use std::collections::HashMap;
use std::sync::RwLock;

use agenz_model::{Caps, ChatRequest, ChatResponse, GatewayDecl, GatewayError, GatewayKind, Value};
use agenz_ports::{Cx, LlmAdapter, TokenSink};
use async_trait::async_trait;
use reqwest::header::{AUTHORIZATION, HeaderMap};

use crate::config::Conf;
use crate::http;
use crate::openai_compatible::{OpenAiCompatAdapter, OpenAiOptions};

pub const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";

/// Keys [`openrouter_headers`] reads.
pub(crate) const WIRE_KEYS: &[&str] = &["api_key", "app_url", "app_title", "app_categories", "require_parameters"];

/// Auth and attribution headers plus wire options from config (`api_key` optional here).
pub(crate) fn openrouter_headers(conf: &Conf<'_>, headers: &mut HeaderMap) -> Result<OpenAiOptions, GatewayError> {
    if let Some(key) = conf.str("api_key")? {
        conf.bearer(headers, AUTHORIZATION.as_str(), &key)?;
    }
    if let Some(url) = conf.str("app_url")? {
        conf.set_header(headers, "http-referer", &url, false)?;
    }
    if let Some(title) = conf.str("app_title")? {
        conf.set_header(headers, "x-openrouter-title", &title, false)?;
    }
    if let Some(cats) = conf.str_list("app_categories")? {
        conf.set_header(headers, "x-openrouter-categories", &cats, false)?;
    }
    Ok(OpenAiOptions {
        stream_usage: false,
        native_openai: false,
        require_parameters: conf.bool("require_parameters")?.unwrap_or(true),
    })
}

/// The OpenRouter adapter.
pub struct OpenRouterAdapter {
    inner: OpenAiCompatAdapter,
    base_url: String,
    model_caps: RwLock<HashMap<String, Caps>>,
}

impl OpenRouterAdapter {
    /// Build from an `openrouter` gateway declaration.
    pub fn from_decl(decl: &GatewayDecl) -> Result<Self, GatewayError> {
        let conf = Conf::new(decl);
        let mut known = WIRE_KEYS.to_vec();
        known.extend(["url", "headers"]);
        conf.warn_unknown(&known);
        conf.req_str_or("api_key", Some("OPENROUTER_API_KEY"))?;
        let base_url = conf.base_url("url", Some(DEFAULT_BASE_URL))?;
        let mut headers = HeaderMap::new();
        conf.headers("headers", &mut headers)?;
        let opts = openrouter_headers(&conf, &mut headers)?;
        let inner = OpenAiCompatAdapter::new(
            GatewayKind::Openrouter,
            Some(GatewayKind::Openrouter),
            headers,
            format!("{base_url}/chat/completions"),
            opts,
        )?;
        Ok(OpenRouterAdapter { inner, base_url, model_caps: RwLock::new(HashMap::new()) })
    }

    /// Load capabilities of every model from `GET {base_url}/models` (D-27): `tools` and
    /// `structured_outputs` in `supported_parameters`, `image` in the input modalities.
    /// Later [`LlmAdapter::caps`] calls prefer these over the static table. Returns the
    /// number of models loaded.
    pub async fn refresh_model_caps(&self, cx: &Cx) -> Result<usize, GatewayError> {
        let url = format!("{}/models", self.base_url);
        let v = http::guarded(cx, async {
            let resp = self.inner.http().get(&url, cx).await?;
            http::read_json(resp).await
        })
        .await?;
        let models = parse_models(&v)?;
        let n = models.len();
        *self.model_caps.write().unwrap_or_else(|e| e.into_inner()) = models;
        Ok(n)
    }
}

fn parse_models(v: &Value) -> Result<HashMap<String, Caps>, GatewayError> {
    let data = v
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| GatewayError::Decode("the models list has no `data` array".into()))?;
    let has = |list: Option<&Value>, item: &str| {
        list.and_then(Value::as_array).is_some_and(|a| a.iter().any(|x| x.as_str() == Some(item)))
    };
    let mut out = HashMap::with_capacity(data.len());
    for m in data {
        let Some(id) = m.get("id").and_then(Value::as_str) else { continue };
        let params = m.get("supported_parameters");
        let caps = Caps {
            tools: has(params, "tools"),
            json_schema: has(params, "structured_outputs"),
            vision: has(m.pointer("/architecture/input_modalities"), "image"),
            streaming: true,
        };
        out.insert(id.to_string(), caps);
    }
    Ok(out)
}

#[async_trait]
impl LlmAdapter for OpenRouterAdapter {
    fn kind(&self) -> &str {
        GatewayKind::Openrouter.as_str()
    }

    fn caps(&self, model: &str) -> Option<Caps> {
        let loaded = self.model_caps.read().unwrap_or_else(|e| e.into_inner()).get(model).copied();
        loaded.or_else(|| self.inner.caps(model))
    }

    async fn chat(&self, req: ChatRequest, cx: &Cx, tokens: Option<TokenSink>) -> Result<ChatResponse, GatewayError> {
        self.inner.chat(req, cx, tokens).await
    }
}
