//! LLM gateway adapters: [`LlmAdapter`] implementations for the built-in gateway
//! `type`s of an agent file's `gateways:` block (spec "Models and gateways").
//!
//! | `type` | wire format | needs | module |
//! |---|---|---|---|
//! | `openrouter` | OpenAI-compatible preset | `api_key` | [`openrouter`] |
//! | `anthropic` | Anthropic Messages | `api_key` | [`anthropic`] |
//! | `openai` | OpenAI Chat Completions, or any compatible server | `url` (default OpenAI's), `api_key` optional | [`openai_compatible`] |
//! | `cloudflare` | the upstream provider's format, through Cloudflare AI Gateway | `account_id`, `gateway_id`, `provider`, the provider's `api_key` | [`cloudflare`] |
//! | `custom` | none: the app's `custom_llm` handler | | |
//!
//! [`build_adapter`] turns a [`GatewayDecl`] (its `config`, with `$env` resolved and
//! defaults filled in by the loader) into an adapter; [`default_gateway`] makes the
//! `openrouter`, `anthropic` and `openai` gateways that exist without a `gateways:`
//! block. Each module documents its config keys; every kind takes `url` to override
//! the endpoint and `headers` for extra headers.
//!
//! **Named models.** A [`ModelDecl`](agenz_model::ModelDecl) is the engine's to apply,
//! not the adapter's: its `model` and `params` (`temperature`, `max_tokens`, ...) go
//! into [`ChatRequest`](agenz_model::ChatRequest)`.model` / `.params`, where each
//! adapter translates the params to its wire format; its `timeout` bounds one attempt
//! through `cx.deadline`; its `retries` and `fallback` are a loop in the engine around
//! [`LlmAdapter::chat`], which uses [`GatewayError::retryable`] and
//! [`GatewayError::retry_after`] to decide. Adapters never retry.
//!
//! Adapters map failures to [`GatewayError`] (with `Retry-After` when sent), stop
//! promptly when `cx.cancel` fires, bound each request by `cx.deadline` and send
//! `traceparent`. With a token sink they stream (SSE) and still return the complete
//! response.

use std::sync::Arc;

use agenz_model::{GatewayDecl, GatewayError, GatewayKind, Map, Value};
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

/// The gateways that exist without a `gateways:` block, and the variable each reads its
/// `api_key` from.
pub const DEFAULT_GATEWAYS: [(&str, GatewayKind, &str); 3] = [
    ("openrouter", GatewayKind::Openrouter, "OPENROUTER_API_KEY"),
    ("anthropic", GatewayKind::Anthropic, "ANTHROPIC_API_KEY"),
    ("openai", GatewayKind::Openai, "OPENAI_API_KEY"),
];

/// Build the adapter for a gateway of any `type` but `custom`.
///
/// Problems are [`GatewayError::Config`] messages that name the gateway
/// (`gateway \`cf\`: config \`account_id\` is required`).
pub fn build_adapter(decl: &GatewayDecl) -> Result<Arc<dyn LlmAdapter>, GatewayError> {
    Ok(match decl.kind {
        GatewayKind::Openai => Arc::new(OpenAiCompatAdapter::from_decl(decl)?),
        GatewayKind::Anthropic => Arc::new(AnthropicAdapter::from_decl(decl)?),
        GatewayKind::Openrouter => Arc::new(OpenRouterAdapter::from_decl(decl)?),
        GatewayKind::Cloudflare => cloudflare::build(decl)?,
        GatewayKind::Custom => {
            return Err(GatewayError::Config(format!(
                "gateway `{}`: `custom` gateways are served by the app's custom_llm handler",
                decl.name
            )));
        }
    })
}

/// One of the gateways that exist without a `gateways:` block: `openrouter`,
/// `anthropic` or `openai` (OpenAI's own API), keyed from `OPENROUTER_API_KEY`,
/// `ANTHROPIC_API_KEY` or `OPENAI_API_KEY` through `env`. `None` for other names.
///
/// When the variable is unset the declaration has no `api_key`: [`build_adapter`] then
/// fails for `openrouter` and `anthropic`, naming the variable, and `openai` sends no
/// key.
pub fn default_gateway(name: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<GatewayDecl> {
    let (_, kind, var) = DEFAULT_GATEWAYS.into_iter().find(|(n, _, _)| *n == name)?;
    let mut config_src = Map::new();
    let mut config = Map::new();
    config_src.insert("api_key".into(), Value::String(format!("$env.{var}")));
    if let Some(key) = env(var).filter(|k| !k.is_empty()) {
        config.insert("api_key".into(), Value::String(key));
    }
    Some(GatewayDecl { name: name.to_string(), kind, config_src, config })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn env(k: &str) -> Option<String> {
        (k == "ANTHROPIC_API_KEY").then(|| "sk-ant".to_string())
    }

    /// The defaults exist by name, read their key from the environment, and build
    /// (`Err` holds text of the build error).
    #[rstest]
    #[case::anthropic_with_key("anthropic", GatewayKind::Anthropic, Some("sk-ant"), Ok("anthropic"))]
    #[case::openai_without_key("openai", GatewayKind::Openai, None, Ok("openai"))]
    #[case::openrouter_without_key("openrouter", GatewayKind::Openrouter, None, Err("OPENROUTER_API_KEY"))]
    fn defaults(
        #[case] name: &str,
        #[case] kind: GatewayKind,
        #[case] key: Option<&str>,
        #[case] built: Result<&str, &str>,
    ) {
        let d = default_gateway(name, &env).unwrap();
        assert_eq!(d.kind, kind);
        assert_eq!(d.config.get("api_key").and_then(Value::as_str), key);
        assert!(d.config_src["api_key"].as_str().unwrap().starts_with("$env."));
        match (build_adapter(&d), built) {
            (Ok(a), Ok(k)) => assert_eq!(a.kind(), k),
            (Err(e), Err(text)) => assert!(e.to_string().contains(text), "{e}"),
            (got, want) => panic!("got {:?}, want {want:?}", got.map(|a| a.kind().to_string())),
        }
    }

    #[test]
    fn other_names_have_no_default() {
        assert!(default_gateway("cf", &env).is_none());
    }

    #[test]
    fn custom_is_rejected() {
        let d = GatewayDecl {
            name: "internal".into(),
            kind: GatewayKind::Custom,
            config_src: Map::new(),
            config: Map::new(),
        };
        assert!(matches!(build_adapter(&d), Err(GatewayError::Config(_))));
    }
}
