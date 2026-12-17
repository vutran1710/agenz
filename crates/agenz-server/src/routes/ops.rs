//! Health, readiness, metrics, the OpenAPI document and fallbacks.

use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::json;

use super::{AppState, ProblemResponse, json};
use crate::protocols::problem::Problem;
use crate::protocols::rest;

/// Routes that need no credential.
pub fn public_routes() -> Router<Arc<AppState>> {
    Router::new().route("/healthz", get(healthz)).route("/readyz", get(readyz))
}

/// Operational routes behind auth.
pub fn authed_routes() -> Router<Arc<AppState>> {
    Router::new().route("/metrics", get(metrics)).route("/openapi.json", get(openapi))
}

async fn healthz() -> Response {
    json(StatusCode::OK, &json!({"status": "ok"}))
}

async fn readyz(State(st): State<Arc<AppState>>) -> Response {
    if st.supervisor.is_draining() {
        return json(StatusCode::SERVICE_UNAVAILABLE, &json!({"status": "draining"}));
    }
    json(StatusCode::OK, &json!({"status": "ready", "agents": st.registry.names()}))
}

async fn metrics(State(st): State<Arc<AppState>>) -> Response {
    let sup = &st.supervisor;
    let body = st.metrics.render(&[
        ("agenz_admission_queue_length", "Invocations waiting for a slot, server-wide.", sup.queued() as f64),
        ("agenz_admission_slots_available", "Server-wide run slots free now.", sup.available_slots() as f64),
        ("agenz_tracked_runs", "Runs whose events are buffered for SSE replay.", sup.tracked_runs() as f64),
        ("agenz_agents", "Agents served.", st.registry.names().len() as f64),
    ]);
    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"));
    resp
}

async fn openapi(State(st): State<Arc<AppState>>) -> Response {
    json(StatusCode::OK, &rest::openapi(env!("CARGO_PKG_VERSION"), &st.registry.names()))
}

pub async fn not_found(uri: Uri) -> Response {
    ProblemResponse(Problem::not_found(uri.path())).into_response()
}

pub async fn method_not_allowed(uri: Uri) -> Response {
    ProblemResponse(Problem::method_not_allowed(format!("`{}` does not support this method", uri.path())))
        .into_response()
}
