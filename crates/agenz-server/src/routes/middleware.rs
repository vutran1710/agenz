//! Middleware: authentication and request metrics.

use std::sync::Arc;

use axum::extract::{MatchedPath, Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use super::{AppState, ProblemResponse};
use crate::auth::AuthError;
use crate::protocols::problem::Problem;

/// Require a credential; on success the [`crate::auth::Principal`] is put in the
/// request extensions.
pub async fn require_auth(State(st): State<Arc<AppState>>, mut req: Request, next: Next) -> Response {
    let h = req.headers();
    let authz = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).map(str::to_string);
    let key = h.get("x-api-key").and_then(|v| v.to_str().ok()).map(str::to_string);
    match st.auth.authenticate(authz.as_deref(), key.as_deref()).await {
        Ok(p) => {
            tracing::debug!(subject = %p.subject, path = %req.uri().path(), "authenticated");
            req.extensions_mut().insert(p);
            next.run(req).await
        }
        Err(AuthError::Missing) => ProblemResponse(Problem::unauthorized(
            "send `Authorization: Bearer <API key or JWT>` or `X-API-Key: <key>`",
        ))
        .into_response(),
        Err(AuthError::Invalid(m)) => ProblemResponse(Problem::unauthorized(m)).into_response(),
    }
}

/// Count requests by method, route template and status.
pub async fn track(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let method = req.method().to_string();
    let route =
        req.extensions().get::<MatchedPath>().map(|p| p.as_str().to_string()).unwrap_or_else(|| "unmatched".into());
    let resp = next.run(req).await;
    st.metrics.http(&method, &route, resp.status().as_u16());
    resp
}
