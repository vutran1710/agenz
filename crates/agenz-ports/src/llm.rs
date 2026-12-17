use std::sync::Arc;

use agenz_model::{Caps, ChatRequest, ChatResponse, GatewayError};
use async_trait::async_trait;

use crate::Cx;

/// Receives streamed text deltas.
pub type TokenSink = Arc<dyn Fn(&str) + Send + Sync>;

/// One gateway: maps the normalized request/response to a provider's wire format.
///
/// Adapters do not retry: retries, fallback and `Retry-After` are the engine's policy.
/// They must stop promptly when `cx.cancel` fires and map provider failures to
/// [`GatewayError`] (with `retry_after` when the provider sends it).
#[async_trait]
pub trait LlmAdapter: Send + Sync {
    /// The adapter kind, e.g. `openrouter`.
    fn kind(&self) -> &str;

    /// Capabilities of `model`, or `None` when unknown (assumed capable, with a warning).
    fn caps(&self, model: &str) -> Option<Caps>;

    /// Send one request. With `tokens`, stream and call it for each text delta; the
    /// returned response is the complete message either way.
    async fn chat(&self, req: ChatRequest, cx: &Cx, tokens: Option<TokenSink>) -> Result<ChatResponse, GatewayError>;
}
