//! Static capability tables. Small and conservative: a model the tables do not know
//! returns `None` (the loader then assumes it capable, with a warning).

use agenz_model::{Caps, GatewayKind};

/// Claude families with tools, structured outputs (`output_config.format`), vision and streaming.
const CLAUDE: &[&str] = &[
    "claude-fable-",
    "claude-mythos-",
    "claude-opus-5",
    "claude-sonnet-5",
    "claude-haiku-5",
    "claude-opus-4-8",
    "claude-opus-4-7",
    "claude-opus-4-6",
    "claude-sonnet-4-6",
    "claude-opus-4-5",
    "claude-sonnet-4-5",
    "claude-haiku-4-5",
    "claude-opus-4-1",
];

/// OpenAI Chat Completions families with tools, `json_schema`, vision and streaming.
const OPENAI: &[&str] = &["gpt-5", "gpt-4.1", "gpt-4o"];
/// Variants of those families that are not general chat models (or lack tools / JSON schema).
const OPENAI_EXCLUDED: &[&str] =
    &["audio", "realtime", "search", "transcribe", "tts", "image", "codex", "-pro", "chat-latest", "gpt-4o-2024-05-13"];
/// OpenAI models known to lack tools and structured output (completion-only).
const OPENAI_TEXT_ONLY: &[&str] = &["gpt-3.5-turbo-instruct"];

/// Gemini families (through OpenRouter or Cloudflare).
const GEMINI: &[&str] = &["gemini-3", "gemini-2.5", "gemini-2.0"];
const GEMINI_EXCLUDED: &[&str] = &["image", "tts", "audio", "embedding", "live"];

/// Static capability lookup for `(kind, model)`; `None` when unknown.
///
/// - `anthropic`: Claude model ids (`claude-sonnet-5-5`).
/// - `openai`: OpenAI model ids (`gpt-4.1-mini`); other servers' models are unknown.
/// - `openrouter`: `author/model` ids for the `anthropic/`, `openai/` and `google/` authors.
/// - `cloudflare`: bare Claude or OpenAI ids, or `provider/model` ids
///   (the Unified API form, e.g. `anthropic/claude-sonnet-5-5`, `google-ai-studio/gemini-2.5-flash`).
pub fn known_caps(kind: GatewayKind, model: &str) -> Option<Caps> {
    match kind {
        GatewayKind::Anthropic => claude(model),
        GatewayKind::Openai => openai(model),
        GatewayKind::Openrouter => routed(model),
        GatewayKind::Cloudflare => {
            if model.contains('/') {
                routed(model)
            } else {
                claude(model).or_else(|| openai(model))
            }
        }
        GatewayKind::Custom => None,
    }
}

fn claude(model: &str) -> Option<Caps> {
    // OpenRouter spells versions with dots (`claude-sonnet-4.5`).
    let m = model.trim().to_ascii_lowercase().replace('.', "-");
    CLAUDE.iter().any(|p| m.starts_with(p)).then_some(Caps::ALL)
}

fn openai(model: &str) -> Option<Caps> {
    let m = model.trim().to_ascii_lowercase();
    if OPENAI_TEXT_ONLY.iter().any(|p| m.starts_with(p)) {
        return Some(Caps::TEXT_ONLY);
    }
    let known = OPENAI.iter().any(|p| m.starts_with(p)) && !OPENAI_EXCLUDED.iter().any(|x| m.contains(x));
    known.then_some(Caps::ALL)
}

fn gemini(model: &str) -> Option<Caps> {
    let m = model.trim().to_ascii_lowercase();
    let known = GEMINI.iter().any(|p| m.starts_with(p)) && !GEMINI_EXCLUDED.iter().any(|x| m.contains(x));
    known.then_some(Caps::ALL)
}

/// `author/model[:variant]` (OpenRouter, Cloudflare Unified API).
fn routed(model: &str) -> Option<Caps> {
    let model = model.trim().trim_start_matches('~');
    let (author, rest) = model.split_once('/')?;
    let rest = rest.split(':').next().unwrap_or(rest);
    match author.to_ascii_lowercase().as_str() {
        "anthropic" => claude(rest),
        "openai" => openai(rest),
        "google" | "google-ai-studio" | "google-vertex-ai" => gemini(rest),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    use GatewayKind::{Anthropic, Cloudflare, Custom, Openai, Openrouter};

    #[rstest]
    #[case::anthropic_opus_5_5(Anthropic, "claude-opus-5-5")]
    #[case::anthropic_sonnet_5_5(Anthropic, "claude-sonnet-5-5")]
    #[case::anthropic_haiku_5_5(Anthropic, "claude-haiku-5-5")]
    #[case::anthropic_fable_5_2(Anthropic, "claude-fable-5-2")]
    #[case::anthropic_dated_sonnet_4_5(Anthropic, "claude-sonnet-4-5-20250929")]
    #[case::openai_gpt_4o(Openai, "gpt-4o")]
    #[case::openai_gpt_4o_mini(Openai, "gpt-4o-mini")]
    #[case::openai_gpt_4_1_nano(Openai, "gpt-4.1-nano")]
    #[case::openai_gpt_5(Openai, "gpt-5")]
    #[case::openai_gpt_5_2(Openai, "gpt-5.2")]
    #[case::openai_gpt_5_mini(Openai, "gpt-5-mini")]
    #[case::openrouter_dotted_claude_version(Openrouter, "anthropic/claude-sonnet-4.5")]
    #[case::openrouter_claude(Openrouter, "anthropic/claude-haiku-5-5")]
    #[case::openrouter_claude_variant(Openrouter, "anthropic/claude-fable-5.2:thinking")]
    #[case::openrouter_openai(Openrouter, "openai/gpt-4.1")]
    #[case::openrouter_gemini(Openrouter, "google/gemini-2.5-flash")]
    #[case::cloudflare_bare_claude(Cloudflare, "claude-sonnet-5-5")]
    #[case::cloudflare_bare_openai(Cloudflare, "gpt-5-mini")]
    #[case::cloudflare_unified_claude(Cloudflare, "anthropic/claude-sonnet-5-5")]
    #[case::cloudflare_unified_gemini(Cloudflare, "google-ai-studio/gemini-2.5-flash")]
    fn known_models_have_all_caps(#[case] kind: GatewayKind, #[case] model: &str) {
        assert_eq!(known_caps(kind, model), Some(Caps::ALL), "{model}");
    }

    #[rstest]
    #[case::openai_gpt_3_5_instruct(Openai, "gpt-3.5-turbo-instruct")]
    #[case::openai_gpt_3_5_instruct_snapshot(Openai, "gpt-3.5-turbo-instruct-0914")]
    #[case::openrouter_gpt_3_5_instruct(Openrouter, "openai/gpt-3.5-turbo-instruct")]
    #[case::cloudflare_bare_gpt_3_5_instruct(Cloudflare, "gpt-3.5-turbo-instruct")]
    fn completion_only_models_have_text_only_caps(#[case] kind: GatewayKind, #[case] model: &str) {
        assert_eq!(known_caps(kind, model), Some(Caps::TEXT_ONLY), "{model}");
    }

    #[rstest]
    #[case::anthropic_sonnet_4(Anthropic, "claude-sonnet-4-20250514")]
    #[case::anthropic_openai_model(Anthropic, "gpt-4o")]
    #[case::openai_audio(Openai, "gpt-4o-audio-preview")]
    #[case::openai_pro(Openai, "gpt-5-pro")]
    #[case::openai_old_snapshot(Openai, "gpt-4o-2024-05-13")]
    #[case::openai_local_model(Openai, "llama3")]
    #[case::openai_gpt_3_5(Openai, "gpt-3.5-turbo")]
    #[case::openrouter_gemini_image(Openrouter, "google/gemini-2.5-flash-image")]
    #[case::openrouter_unknown_author(Openrouter, "meta-llama/llama-3.3-70b")]
    #[case::openrouter_bare_id(Openrouter, "claude-sonnet-5-5")]
    #[case::cloudflare_workers_ai(Cloudflare, "workers-ai/@cf/meta/llama-3.1-8b-instruct")]
    #[case::custom_anything(Custom, "anything")]
    fn unknown_models_have_no_caps(#[case] kind: GatewayKind, #[case] model: &str) {
        assert_eq!(known_caps(kind, model), None, "{model}");
    }
}
