//! RFC 9457 problem details (`application/problem+json`): the error body of every HTTP
//! route except A2A's JSON-RPC method errors.

use agenz::EngineError;
use agenz::model::StoreError;
use serde_json::{Map, Value, json};

pub const CONTENT_TYPE: &str = "application/problem+json";

/// A problem: HTTP status, a stable type slug, a title and a detail message.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub status: u16,
    /// Stable identifier; the `type` member is `urn:agenz:problem:<slug>`.
    pub slug: &'static str,
    pub title: &'static str,
    pub detail: String,
    /// Extension members.
    pub extra: Map<String, Value>,
    /// Seconds for a `Retry-After` header (429, 503).
    pub retry_after: Option<u64>,
}

impl Problem {
    pub fn new(status: u16, slug: &'static str, title: &'static str, detail: impl Into<String>) -> Self {
        Problem { status, slug, title, detail: detail.into(), extra: Map::new(), retry_after: None }
    }

    /// Add an extension member.
    pub fn with(mut self, key: &str, value: Value) -> Self {
        self.extra.insert(key.to_string(), value);
        self
    }

    pub fn retry_after(mut self, secs: u64) -> Self {
        self.retry_after = Some(secs.max(1));
        self
    }

    pub fn type_uri(&self) -> String {
        format!("urn:agenz:problem:{}", self.slug)
    }

    /// The JSON body.
    pub fn body(&self) -> Value {
        let mut m = Map::new();
        m.insert("type".into(), json!(self.type_uri()));
        m.insert("title".into(), json!(self.title));
        m.insert("status".into(), json!(self.status));
        m.insert("detail".into(), json!(self.detail));
        for (k, v) in &self.extra {
            m.insert(k.clone(), v.clone());
        }
        Value::Object(m)
    }

    pub fn bad_request(detail: impl Into<String>) -> Self {
        Problem::new(400, "bad-request", "Bad request", detail)
    }

    pub fn invalid_json(detail: impl Into<String>) -> Self {
        Problem::new(400, "invalid-json", "The request body is not valid JSON", detail)
    }

    pub fn invalid_input(detail: impl Into<String>) -> Self {
        Problem::new(400, "invalid-input", "The run input does not match the agent's inputs", detail)
    }

    pub fn unknown_agent(agent: &str) -> Self {
        Problem::new(404, "agent-not-found", "No such agent", format!("no agent `{agent}` is served here"))
            .with("agent", json!(agent))
    }

    pub fn unknown_run(run_id: &str) -> Self {
        Problem::new(404, "run-not-found", "No such run", format!("run `{run_id}` is unknown"))
            .with("run_id", json!(run_id))
    }

    pub fn not_found(path: &str) -> Self {
        Problem::new(404, "not-found", "Not found", format!("no route for `{path}`"))
    }

    pub fn method_not_allowed(detail: impl Into<String>) -> Self {
        Problem::new(405, "method-not-allowed", "Method not allowed", detail)
    }

    pub fn unauthorized(detail: impl Into<String>) -> Self {
        Problem::new(401, "unauthorized", "Authentication required", detail)
    }

    pub fn forbidden_agent(agent: &str) -> Self {
        Problem::new(403, "forbidden", "Not allowed", format!("this credential may not use agent `{agent}`"))
            .with("agent", json!(agent))
    }

    pub fn too_large(limit: usize) -> Self {
        Problem::new(
            413,
            "body-too-large",
            "Request body too large",
            format!("request bodies are limited to {limit} bytes"),
        )
        .with("limit", json!(limit))
    }

    pub fn too_many_runs(retry_after: u64) -> Self {
        Problem::new(429, "too-many-runs", "Too many runs", "every run slot and the run queue are full; retry later")
            .retry_after(retry_after)
    }

    pub fn draining(retry_after: u64) -> Self {
        Problem::new(
            503,
            "shutting-down",
            "The server is shutting down",
            "new runs are not accepted while the server drains",
        )
        .retry_after(retry_after)
    }

    pub fn conflict(slug: &'static str, title: &'static str, detail: impl Into<String>) -> Self {
        Problem::new(409, slug, title, detail)
    }

    pub fn internal(detail: impl Into<String>) -> Self {
        Problem::new(500, "internal", "Internal server error", detail)
    }

    /// The problem for an engine error that prevented a run from starting or resuming.
    pub fn from_engine(e: &EngineError) -> Self {
        match e {
            EngineError::InvalidInput(m) => Problem::invalid_input(m.clone()),
            EngineError::UnknownRun(id) => Problem::unknown_run(&id.to_string()),
            EngineError::NotPaused { run_id, status } => Problem::conflict(
                "run-not-paused",
                "The run is not paused",
                format!("run {run_id} is {status}, not paused"),
            )
            .with("run_id", json!(run_id))
            .with("run_status", json!(status)),
            EngineError::InvalidAnswer { key, message } => Problem::new(
                400,
                "invalid-answer",
                "An answer does not match its ask",
                format!("invalid answer for `{key}`: {message}"),
            )
            .with("ask_key", json!(key)),
            EngineError::IncompatibleCheckpoint(m) => Problem::conflict(
                "incompatible-checkpoint",
                "The run was started by another version of the agent",
                m.clone(),
            ),
            EngineError::WrongAgent(id, agent) => Problem::conflict(
                "wrong-agent",
                "The run belongs to another agent",
                format!("run {id} belongs to agent `{agent}`"),
            ),
            EngineError::Store(s @ StoreError::Conflict { .. }) => {
                Problem::conflict("run-conflict", "Another worker changed the run first", s.to_string())
            }
            EngineError::Store(s) => {
                Problem::new(503, "store-unavailable", "The checkpoint store failed", s.to_string())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenz::RunId;
    use rstest::rstest;

    #[rstest]
    #[case::invalid_input(EngineError::InvalidInput("x".into()), 400, "invalid-input")]
    #[case::unknown_run(EngineError::UnknownRun(RunId::new()), 404, "run-not-found")]
    #[case::not_paused(EngineError::NotPaused { run_id: RunId::new(), status: "completed".into() }, 409, "run-not-paused")]
    #[case::invalid_answer(EngineError::InvalidAnswer { key: "k".into(), message: "m".into() }, 400, "invalid-answer")]
    #[case::incompatible(EngineError::IncompatibleCheckpoint("d".into()), 409, "incompatible-checkpoint")]
    #[case::wrong_agent(EngineError::WrongAgent(RunId::new(), "b".into()), 409, "wrong-agent")]
    #[case::conflict(EngineError::Store(StoreError::Conflict { expected: Some(1), actual: Some(2) }), 409, "run-conflict")]
    #[case::store(EngineError::Store(StoreError::Io("disk".into())), 503, "store-unavailable")]
    fn engine_errors(#[case] e: EngineError, #[case] status: u16, #[case] slug: &str) {
        let p = Problem::from_engine(&e);
        assert_eq!((p.status, p.slug), (status, slug));
        let body = p.body();
        assert_eq!(body["type"], format!("urn:agenz:problem:{slug}"));
        assert_eq!(body["status"], status);
        assert!(body["title"].is_string() && body["detail"].is_string());
    }

    #[rstest]
    #[case::too_many(Problem::too_many_runs(3), 429, Some(3))]
    #[case::draining(Problem::draining(0), 503, Some(1))]
    #[case::too_large(Problem::too_large(10), 413, None)]
    #[case::unauthorized(Problem::unauthorized("x"), 401, None)]
    #[case::forbidden(Problem::forbidden_agent("a"), 403, None)]
    fn http_problems(#[case] p: Problem, #[case] status: u16, #[case] retry: Option<u64>) {
        assert_eq!((p.status, p.retry_after), (status, retry));
        assert_eq!(p.body()["status"], status);
    }
}
