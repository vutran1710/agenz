//! LLM gateway adapters: [`LlmAdapter`] implementations for the built-in adapter kinds.
//!
//! | adapter | wire format | module |
//! |---|---|---|
//! | `openai_compatible` | OpenAI Chat Completions | [`openai_compatible`] |
//! | `anthropic` | Anthropic Messages | [`anthropic`] |
//! | `openrouter` | OpenAI-compatible preset | [`openrouter`] |
//! | `cloudflare_ai_gateway` | the upstream provider's format, through the gateway | [`cloudflare`] |
//!
//! Each module documents its config keys. Adapters do not retry (the engine does); they
//! map failures to [`GatewayError`] (with `Retry-After` when sent), stop promptly when
//! `cx.cancel` fires, bound each request by `cx.deadline` and send `traceparent`. With a
//! token sink they stream (SSE) and still return the complete response.

use std::sync::Arc;

use agenz_model::{AdapterKind, GatewayDecl, GatewayError, Map, Value};
use agenz_ports::LlmAdapter;

pub mod anthropic;
mod caps;
pub mod cloudflare;
mod config;
mod http;
pub mod openai_compatible;
pub mod openrouter;

pub use anthropic::AnthropicAdapter;
pub use caps::known_caps;
pub use openai_compatible::OpenAiCompatAdapter;
pub use openrouter::OpenRouterAdapter;

/// Build an adapter for a non-custom gateway. `decl.config` is already `$env`-resolved.
pub fn build_adapter(decl: &GatewayDecl) -> Result<Arc<dyn LlmAdapter>, GatewayError> {
    Ok(match decl.adapter {
        AdapterKind::OpenaiCompatible => Arc::new(OpenAiCompatAdapter::from_decl(decl)?),
        AdapterKind::Anthropic => Arc::new(AnthropicAdapter::from_decl(decl)?),
        AdapterKind::Openrouter => Arc::new(OpenRouterAdapter::from_decl(decl)?),
        AdapterKind::CloudflareAiGateway => cloudflare::build(decl)?,
        AdapterKind::Custom => {
            return Err(GatewayError::Config(format!(
                "gateway `{}`: `custom` gateways are served by the host's custom_llm handler",
                decl.name
            )));
        }
    })
}

/// Built-in defaults when an agent file has no `gateways` block: names `openrouter`,
/// `anthropic` and `openai` resolve to adapters reading `OPENROUTER_API_KEY` /
/// `ANTHROPIC_API_KEY` / `OPENAI_API_KEY` through `env`. Returns `None` for other names.
///
/// When the variable is unset the declaration has no `api_key`, and [`build_adapter`]
/// reports which variable is missing.
pub fn default_gateway(name: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<GatewayDecl> {
    let (adapter, var, base_url) = match name {
        "openrouter" => (AdapterKind::Openrouter, "OPENROUTER_API_KEY", None),
        "anthropic" => (AdapterKind::Anthropic, "ANTHROPIC_API_KEY", None),
        "openai" => (AdapterKind::OpenaiCompatible, "OPENAI_API_KEY", Some("https://api.openai.com/v1")),
        _ => return None,
    };
    let mut config_src = Map::new();
    let mut config = Map::new();
    if let Some(url) = base_url {
        config_src.insert("base_url".into(), Value::String(url.into()));
        config.insert("base_url".into(), Value::String(url.into()));
    }
    config_src.insert("api_key".into(), Value::String(format!("$env.{var}")));
    if let Some(key) = env(var).filter(|k| !k.is_empty()) {
        config.insert("api_key".into(), Value::String(key));
    }
    Some(GatewayDecl { name: name.to_string(), adapter, config_src, config, handler: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let env = |k: &str| (k == "ANTHROPIC_API_KEY").then(|| "sk-ant".to_string());
        let a = default_gateway("anthropic", &env).unwrap();
        assert_eq!(a.adapter, AdapterKind::Anthropic);
        assert_eq!(a.config["api_key"], "sk-ant");
        assert_eq!(a.config_src["api_key"], "$env.ANTHROPIC_API_KEY");
        assert_eq!(build_adapter(&a).unwrap().kind(), "anthropic");

        let o = default_gateway("openai", &env).unwrap();
        assert_eq!(o.config["base_url"], "https://api.openai.com/v1");
        assert!(o.config.get("api_key").is_none());

        let r = default_gateway("openrouter", &env).unwrap();
        let err = build_adapter(&r).err().unwrap();
        assert!(err.to_string().contains("OPENROUTER_API_KEY"), "{err}");

        assert!(default_gateway("cf", &env).is_none());
    }

    #[test]
    fn custom_is_rejected() {
        let d = GatewayDecl {
            name: "internal".into(),
            adapter: AdapterKind::Custom,
            config_src: Map::new(),
            config: Map::new(),
            handler: Some("h".into()),
        };
        assert!(matches!(build_adapter(&d), Err(GatewayError::Config(_))));
    }
}
