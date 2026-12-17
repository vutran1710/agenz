//! `cloudflare_ai_gateway`: routes to an upstream provider through Cloudflare AI Gateway's
//! provider-native endpoints, `{base_url}/{account_id}/{gateway_id}/{provider}/{path}`.
//!
//! Config:
//!
//! | key | | |
//! |---|---|---|
//! | `account_id`, `gateway_id` | required | |
//! | `provider` | required | `anthropic` (Messages API), `openai`, `openrouter`, or any other provider with an OpenAI-compatible endpoint (`compat` is the Unified API: models named `provider/model`) |
//! | `api_key` | optional | the provider key, in the provider's own header (`x-api-key` for Anthropic, Bearer otherwise); omit it to use a key stored in the gateway (BYOK) or Unified Billing |
//! | `gateway_token` | optional | `cf-aig-authorization: Bearer …` for authenticated gateways |
//! | `base_url` | default `https://gateway.ai.cloudflare.com/v1` | |
//! | `path` | optional | endpoint path after the provider; defaults: `anthropic` → `v1/messages`, every other provider → `chat/completions` |
//! | `cache_ttl` | optional | seconds, `cf-aig-cache-ttl` |
//! | `skip_cache` | optional | bool, `cf-aig-skip-cache` |
//! | `cache_key` | optional | `cf-aig-cache-key` |
//! | `metadata` | optional | object, `cf-aig-metadata` (≤ 10 scalar entries) |
//! | `request_timeout_ms` | optional | `cf-aig-request-timeout` (time to first byte) |
//! | `byok_alias` | optional | `cf-aig-byok-alias` |
//! | `collect_log` | optional | bool, `cf-aig-collect-log` |
//! | `headers` | optional | object of extra headers |
//!
//! Provider options pass through: `anthropic_version`, `max_tokens`, `beta` (Anthropic);
//! `stream_usage` (OpenAI-compatible); `app_url`, `app_title`, `app_categories`,
//! `require_parameters` (OpenRouter). Gateway-side retries (`cf-aig-max-attempts`) are not
//! exposed: the engine retries.
//!
//! The OpenRouter path is `…/openrouter/chat/completions` (Cloudflare's page text and SDK
//! example; its cURL example shows `…/openrouter/v1/chat/completions`; set `path` if needed).

use std::sync::Arc;

use agenz_model::{AdapterKind, GatewayDecl, GatewayError, Value};
use agenz_ports::LlmAdapter;
use reqwest::header::{AUTHORIZATION, HeaderMap};

use crate::anthropic::{self, AnthropicAdapter};
use crate::config::{Conf, path_segment};
use crate::openai_compatible::{OpenAiCompatAdapter, OpenAiOptions};
use crate::openrouter;

pub const DEFAULT_BASE_URL: &str = "https://gateway.ai.cloudflare.com/v1";

const KEYS: &[&str] = &[
    "account_id",
    "gateway_id",
    "provider",
    "gateway_token",
    "base_url",
    "path",
    "cache_ttl",
    "skip_cache",
    "cache_key",
    "metadata",
    "request_timeout_ms",
    "byok_alias",
    "collect_log",
    "headers",
    "stream_usage",
];

/// Build the adapter for a `cloudflare_ai_gateway` declaration.
pub fn build(decl: &GatewayDecl) -> Result<Arc<dyn LlmAdapter>, GatewayError> {
    let conf = Conf::new(decl);
    let mut known = KEYS.to_vec();
    known.extend(anthropic::WIRE_KEYS);
    known.extend(openrouter::WIRE_KEYS);
    conf.warn_unknown(&known);

    let account = path_segment(&conf, "account_id")?;
    let gateway = path_segment(&conf, "gateway_id")?;
    let provider = path_segment(&conf, "provider")?.to_ascii_lowercase();
    let base = conf.base_url("base_url", Some(DEFAULT_BASE_URL))?;
    let path = match conf.str("path")? {
        Some(p) => p.trim_matches('/').to_string(),
        None if provider == "anthropic" => "v1/messages".to_string(),
        None => "chat/completions".to_string(),
    };
    let url = format!("{base}/{account}/{gateway}/{provider}/{path}");

    let mut headers = HeaderMap::new();
    conf.headers("headers", &mut headers)?;
    gateway_headers(&conf, &mut headers)?;

    let kind = AdapterKind::CloudflareAiGateway;
    Ok(match provider.as_str() {
        "anthropic" => {
            let opts = anthropic::anthropic_headers(&conf, &mut headers)?;
            Arc::new(AnthropicAdapter::new(kind, Some(AdapterKind::Anthropic), headers, url, opts)?)
        }
        "openrouter" => {
            let opts = openrouter::openrouter_headers(&conf, &mut headers)?;
            Arc::new(OpenAiCompatAdapter::new(kind, Some(AdapterKind::Openrouter), headers, url, opts)?)
        }
        other => {
            if let Some(key) = conf.str("api_key")? {
                conf.bearer(&mut headers, AUTHORIZATION.as_str(), &key)?;
            }
            let opts = OpenAiOptions {
                stream_usage: conf.bool("stream_usage")?.unwrap_or(true),
                native_openai: other == "openai",
                require_parameters: false,
            };
            let caps_kind = match other {
                "openai" => Some(AdapterKind::OpenaiCompatible),
                "compat" => Some(AdapterKind::CloudflareAiGateway),
                _ => None,
            };
            Arc::new(OpenAiCompatAdapter::new(kind, caps_kind, headers, url, opts)?)
        }
    })
}

/// `cf-aig-*` headers.
fn gateway_headers(conf: &Conf<'_>, h: &mut HeaderMap) -> Result<(), GatewayError> {
    if let Some(token) = conf.str("gateway_token")? {
        conf.bearer(h, "cf-aig-authorization", &token)?;
    }
    if let Some(ttl) = conf.u64("cache_ttl")? {
        conf.set_header(h, "cf-aig-cache-ttl", &ttl.to_string(), false)?;
    }
    if let Some(skip) = conf.bool("skip_cache")? {
        conf.set_header(h, "cf-aig-skip-cache", &skip.to_string(), false)?;
    }
    if let Some(key) = conf.str("cache_key")? {
        conf.set_header(h, "cf-aig-cache-key", &key, false)?;
    }
    if let Some(meta) = conf.object("metadata")? {
        if meta.len() > 10 || meta.values().any(|v| !(v.is_string() || v.is_number() || v.is_boolean())) {
            return Err(conf.err("config `metadata` must have at most 10 entries with string, number or bool values"));
        }
        conf.set_header(h, "cf-aig-metadata", &Value::Object(meta.clone()).to_string(), false)?;
    }
    if let Some(ms) = conf.u64("request_timeout_ms")? {
        conf.set_header(h, "cf-aig-request-timeout", &ms.to_string(), false)?;
    }
    if let Some(alias) = conf.str("byok_alias")? {
        conf.set_header(h, "cf-aig-byok-alias", &alias, false)?;
    }
    if let Some(log) = conf.bool("collect_log")? {
        conf.set_header(h, "cf-aig-collect-log", &log.to_string(), false)?;
    }
    Ok(())
}
