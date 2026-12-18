//! Building and running the server: load agents, open the store, serve until the
//! shutdown signal, then drain gracefully.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::auth::Authenticator;
use crate::config::ServerConfig;
use crate::error::ServerError;
use crate::metrics::Metrics;
use crate::registry::Registry;
use crate::routes::{self, AppState, Settings};
use crate::runs::{Supervisor, SupervisorConfig};

/// A built server: agents loaded and checked, store open. Serve it with
/// [`Server::serve`], or mount [`Server::router`] in another axum app.
pub struct Server {
    state: Arc<AppState>,
    listen: String,
    grace: Duration,
    purge_interval: Duration,
    /// The server's `checkpoints.keep`, which overrides each agent's own.
    keep: Option<Duration>,
}

/// Load every agent, check what each needs against the config (`provide:`,
/// `allow_commands`, channel kinds), open the checkpoint store and set up auth.
pub async fn build(config: ServerConfig) -> Result<Server, ServerError> {
    let registry = {
        let cfg = config.clone();
        tokio::task::spawn_blocking(move || Registry::load(&cfg))
            .await
            .map_err(|e| ServerError::Io(format!("loading agents failed: {e}")))??
    };
    let auth = Authenticator::from_config(config.auth.as_ref())?;
    if auth.is_open() {
        tracing::warn!("no `auth` is configured: every route is open to anyone who can reach the server");
    }
    if !config.context_from_token.is_empty() && !config.has_jwt() {
        tracing::warn!(
            "`context_from_token` is set but `auth.jwt` is not: only JWTs carry claims, so no context comes from tokens"
        );
    }
    let metrics = Arc::new(Metrics::default());
    let l = &config.limits;
    let supervisor = Supervisor::new(
        registry.names(),
        SupervisorConfig {
            max_concurrent_runs: l.max_concurrent_runs,
            per_agent_concurrent_runs: l.per_agent_concurrent_runs,
            max_queued_runs: l.max_queued_runs,
            events_retention: config.events.retention.duration(),
            paused_retention: config.events.paused_retention.duration(),
            max_events_per_run: config.events.max_per_run,
        },
        metrics.clone(),
    );
    let settings = Settings {
        protocols: config.protocols,
        public_url: config.public_url.clone(),
        max_body: l.max_body_bytes,
        max_wait: l.max_wait.duration(),
        retry_after_secs: l.retry_after.duration().as_secs().max(1),
        public_agent_cards: config.auth.as_ref().is_some_and(|a| a.public_agent_cards),
        context_from_token: config.context_from_token.clone(),
    };
    let state =
        Arc::new(AppState { registry: Arc::new(registry), supervisor, auth: Arc::new(auth), metrics, settings });
    Ok(Server {
        state,
        listen: config.listen.clone(),
        grace: config.shutdown_grace.duration(),
        purge_interval: config.purge_interval.duration().max(Duration::from_secs(1)),
        keep: config.checkpoints.keep.map(|d| d.duration()),
    })
}

impl Server {
    /// The router with every enabled route group, auth, metrics and the body cap.
    pub fn router(&self) -> Router {
        routes::router(self.state.clone())
    }

    /// Names of the served agents.
    pub fn agents(&self) -> Vec<String> {
        self.state.registry.names()
    }

    /// The configured listen address.
    pub fn listen_addr(&self) -> &str {
        &self.listen
    }

    /// Bind the configured address and serve until `shutdown` resolves, then drain.
    pub async fn serve(self, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<(), ServerError> {
        let listener = TcpListener::bind(&self.listen)
            .await
            .map_err(|e| ServerError::Io(format!("cannot listen on {}: {e}", self.listen)))?;
        self.serve_with_listener(listener, shutdown).await
    }

    /// Serve on an already bound listener until `shutdown` resolves. On shutdown the
    /// server stops accepting, lets runs in flight finish for up to `shutdown_grace`,
    /// cancels the rest (they checkpoint as stopped), ends open streams and returns.
    pub async fn serve_with_listener(
        self,
        listener: TcpListener,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), ServerError> {
        let stop = CancellationToken::new();
        {
            let stop = stop.clone();
            tokio::spawn(async move {
                shutdown.await;
                stop.cancel();
            });
        }
        let purge = tokio::spawn(purge_loop(self.state.clone(), self.purge_interval, self.keep, stop.clone()));
        let drain = {
            let sup = self.state.supervisor.clone();
            let stop = stop.clone();
            let grace = self.grace;
            tokio::spawn(async move {
                stop.cancelled().await;
                tracing::info!(grace = ?grace, "shutting down: draining runs");
                sup.shutdown(grace).await;
            })
        };
        if let Ok(addr) = listener.local_addr() {
            tracing::info!(%addr, agents = ?self.agents(), "agenz server listening");
        }
        let served = axum::serve(listener, self.router()).with_graceful_shutdown(stop.clone().cancelled_owned()).await;
        stop.cancel();
        let _ = drain.await;
        purge.abort();
        served.map_err(|e| ServerError::Io(format!("server error: {e}")))
    }
}

/// Purge expired checkpoints every `every`: with the server's `checkpoints.keep` when
/// set, otherwise through each agent's own `checkpoints.keep`.
async fn purge_loop(state: Arc<AppState>, every: Duration, keep: Option<Duration>, stop: CancellationToken) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tick.tick() => {}
        }
        let purged = match keep {
            Some(r) => {
                let before = routes::now_ms().saturating_sub(r.as_millis() as u64);
                state.registry.store().purge(before).await.map_err(|e| e.to_string())
            }
            None => {
                let mut total = Ok(0);
                for a in state.registry.iter() {
                    match a.agent.purge_expired().await {
                        Ok(n) => total = total.map(|t| t + n),
                        Err(e) => total = Err(e.to_string()),
                    }
                }
                total
            }
        };
        match purged {
            Ok(0) => {}
            Ok(n) => tracing::info!(runs = n, "purged expired checkpoints"),
            Err(e) => tracing::warn!(error = %e, "purging expired checkpoints failed"),
        }
    }
}

/// Resolves on Ctrl-C or SIGTERM.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
}

/// Load the config file, build the server and serve until SIGTERM or Ctrl-C, with
/// graceful shutdown.
pub async fn run_from_config_file(path: &Path) -> Result<(), ServerError> {
    let config = ServerConfig::from_file(path)?;
    let server = build(config).await?;
    server.serve(shutdown_signal()).await
}
