//! Channel plugins written in JavaScript: [`NodeChannel`] is the
//! [`agenz::HumanChannel`] the facade sees for each kind registered with
//! `agent.channel(...)`.
//!
//! `ask` goes through the bridge as a call of kind `channel`, named by the channel kind,
//! with the payload `{"person": <plugin view>, "request": <AskRequest>}`; `say` as a call
//! of kind `channel_say` with `{"person", "request": <SayRequest>}` (a plugin without
//! `say` returns null at once).
//!
//! `check` cannot call JavaScript: the facade runs it synchronously inside `seal`, on the
//! thread that blocks JavaScript. So the wrapper runs every plugin's `check` just before
//! sealing, on the people `NativeAgent.channelPeople()` lists, and hands the failures to `seal`:
//! `channels: [{"kind", "rejected": {"<person>": "<message>"}}]`. [`NodeChannel::check`]
//! returns the stored message, and the facade reports it like any other channel's.

use std::collections::HashMap;
use std::sync::Arc;

use agenz::HumanChannel;
use agenz::model::{AskRequest, HostError, PersonDecl, SayRequest};
use agenz::ports::{Cx, HumanReply, async_trait};
use serde_json::{Value, json};

use crate::bridge::{Bridge, Reply};
use crate::errors;

/// One registered kind, as `seal` receives it.
#[cfg_attr(test, derive(Debug, PartialEq))]
pub struct ChannelSpec {
    pub kind: String,
    /// Check failures, by person name.
    pub rejected: HashMap<String, String>,
}

/// `channels` of the registry JSON `seal` receives; absent means none.
pub fn parse_specs(registry: &Value) -> napi::Result<Vec<ChannelSpec>> {
    let bad = |m: &str| errors::internal(format!("registry.channels: {m}"));
    let items = match registry.get("channels") {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(bad("must be a list")),
    };
    items
        .iter()
        .map(|item| {
            let kind = item.get("kind").and_then(Value::as_str).ok_or_else(|| bad("an entry has no string `kind`"))?;
            let rejected = match item.get("rejected") {
                None | Some(Value::Null) => HashMap::new(),
                Some(Value::Object(m)) => m
                    .iter()
                    .map(|(name, message)| match message {
                        Value::String(s) => Ok((name.clone(), s.clone())),
                        _ => Err(bad(&format!("`{kind}`: the message for `{name}` is not a string"))),
                    })
                    .collect::<napi::Result<_>>()?,
                Some(_) => return Err(bad(&format!("`{kind}`: `rejected` must be an object"))),
            };
            Ok(ChannelSpec { kind: kind.to_string(), rejected })
        })
        .collect()
}

/// A channel kind served by a JavaScript plugin.
pub struct NodeChannel {
    spec: ChannelSpec,
    bridge: Arc<Bridge>,
}

impl NodeChannel {
    pub fn new(spec: ChannelSpec, bridge: Arc<Bridge>) -> Self {
        NodeChannel { spec, bridge }
    }
}

/// The verdict of the plugin's `check` for `person`, as the wrapper recorded it.
fn verdict(spec: &ChannelSpec, person: &str) -> Result<(), String> {
    match spec.rejected.get(person) {
        Some(message) => Err(message.clone()),
        None => Ok(()),
    }
}

#[async_trait]
impl HumanChannel for NodeChannel {
    fn kind(&self) -> &str {
        &self.spec.kind
    }

    fn check(&self, person: &PersonDecl) -> Result<(), String> {
        verdict(&self.spec, &person.name)
    }

    async fn ask(&self, person: &PersonDecl, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError> {
        let request = serde_json::to_value(request).map_err(|e| HostError::failed(e.to_string()))?;
        let payload = json!({ "person": person.plugin_view(), "request": request });
        match self.bridge.call("channel", &self.spec.kind, payload, cx).await {
            Ok(Reply::Value(v)) => Ok(HumanReply::Answer(v)),
            Ok(Reply::Defer) => Ok(HumanReply::Defer),
            Err(e) => Err(e.into_host()),
        }
    }

    async fn say(&self, person: &PersonDecl, request: &SayRequest, cx: &Cx) -> Result<(), HostError> {
        let request = serde_json::to_value(request).map_err(|e| HostError::failed(e.to_string()))?;
        let payload = json!({ "person": person.plugin_view(), "request": request });
        match self.bridge.call("channel_say", &self.spec.kind, payload, cx).await {
            Ok(_) => Ok(()),
            Err(e) => Err(e.into_host()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rstest::rstest;
    use serde_json::{Value, json};

    use super::{ChannelSpec, parse_specs, verdict};

    fn spec(kind: &str, rejected: &[(&str, &str)]) -> ChannelSpec {
        let rejected: HashMap<String, String> = rejected.iter().map(|(n, m)| (n.to_string(), m.to_string())).collect();
        ChannelSpec { kind: kind.into(), rejected }
    }

    #[rstest]
    #[case::absent(json!({}), vec![])]
    #[case::null(json!({ "channels": null }), vec![])]
    #[case::empty(json!({ "channels": [] }), vec![])]
    #[case::no_rejections(json!({ "channels": [{ "kind": "slack" }] }), vec![spec("slack", &[])])]
    #[case::null_rejections(json!({ "channels": [{ "kind": "slack", "rejected": null }] }), vec![spec("slack", &[])])]
    #[case::rejections(
        json!({ "channels": [
            { "kind": "slack", "rejected": { "oncall": "channel must start with #" } },
            { "kind": "http", "rejected": {} },
        ] }),
        vec![spec("slack", &[("oncall", "channel must start with #")]), spec("http", &[])]
    )]
    fn specs_parse(#[case] registry: Value, #[case] want: Vec<ChannelSpec>) {
        assert_eq!(parse_specs(&registry).unwrap_or_else(|e| panic!("{}", e.reason)), want);
    }

    #[rstest]
    #[case::not_a_list(json!({ "channels": { "kind": "slack" } }), "must be a list")]
    #[case::no_kind(json!({ "channels": [{ "rejected": {} }] }), "no string `kind`")]
    #[case::kind_not_a_string(json!({ "channels": [{ "kind": 3 }] }), "no string `kind`")]
    #[case::rejected_not_an_object(json!({ "channels": [{ "kind": "slack", "rejected": ["x"] }] }), "must be an object")]
    #[case::message_not_a_string(json!({ "channels": [{ "kind": "slack", "rejected": { "oncall": 1 } }] }), "not a string")]
    fn bad_specs_are_internal_errors(#[case] registry: Value, #[case] message: &str) {
        let Err(e) = parse_specs(&registry) else { panic!("accepted {registry}") };
        assert!(e.reason.contains(r#""code":"Internal""#), "{}", e.reason);
        assert!(e.reason.contains(message), "{}", e.reason);
    }

    #[rstest]
    #[case::accepted("lead", Ok(()))]
    #[case::rejected("oncall", Err("channel must start with #".to_string()))]
    fn check_returns_the_recorded_verdict(#[case] person: &str, #[case] want: Result<(), String>) {
        let s = spec("slack", &[("oncall", "channel must start with #")]);
        assert_eq!(verdict(&s, person), want);
    }
}
