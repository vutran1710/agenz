//! [`HumanChannel`]: how a question reaches a person declared in the `ask:` block.

use agenz_model::{AskRequest, HostError, PersonDecl, SayRequest};
use async_trait::async_trait;

use crate::{Cx, HumanReply};

/// Delivers questions to people over one kind of channel: the key under
/// `ask.<name>` (`ask.admin.slack: {...}` is kind `slack`).
///
/// `http` is built in, beside `{}` (the app), `pause` and `cli`. Any other kind (Slack,
/// e-mail, Telegram, WhatsApp, a ticket queue) is a plugin the host registers; an agent that declares a kind nobody
/// registered fails its registration check, unless something else answers that
/// person (a handler registered for them, mocked answers, or the CLI's terminal).
#[async_trait]
pub trait HumanChannel: Send + Sync {
    /// The kind this channel serves, e.g. `slack`.
    fn kind(&self) -> &str;

    /// Check one person's channel config when the agent is built: the config is
    /// `person.channel`'s `config`, with `$env` resolved. An error fails building the
    /// agent, reported at `ask.<name>.<kind>` (the message need not say where).
    fn check(&self, person: &PersonDecl) -> Result<(), String> {
        let _ = person;
        Ok(())
    }

    /// Put the question to `person`: return the answer, or `Defer` after delivering it
    /// when the answer comes back later (a webhook, a reply in a chat), through
    /// `resume`. An error fails the step; `HostError::Timeout` means nobody answered in
    /// time (the ask's `default`, else the step's `on_error`). `cx.deadline` is the
    /// ask's deadline, and `cx.cancel` fires when the run is cancelled.
    async fn ask(&self, person: &PersonDecl, request: &AskRequest, cx: &Cx) -> Result<HumanReply, HostError>;

    /// Tell `person` what a `say:` step says; nothing comes back. An error fails the
    /// step. A channel that leaves this out delivers nothing (the run's `said` event
    /// still carries the message).
    async fn say(&self, person: &PersonDecl, request: &SayRequest, cx: &Cx) -> Result<(), HostError> {
        let _ = (person, request, cx);
        Ok(())
    }
}
