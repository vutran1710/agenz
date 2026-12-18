//! [`CallPolicy`]: a tool's `timeout` (per call) and `retries` (default 0), applied
//! under the step's deadline and cancellation.

use std::future::Future;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agenz_model::{Backoff, HostError, ToolDecl};
use agenz_ports::Cx;

/// One attempt's failure: worth another attempt, or final.
#[derive(Debug)]
pub(crate) enum Failure {
    Retry(HostError),
    Final(HostError),
}

impl From<HostError> for Failure {
    /// Failures and timeouts are worth another attempt; cancellation, unknown names and
    /// invalid output are not.
    fn from(e: HostError) -> Self {
        match e {
            HostError::Failed { .. } | HostError::Timeout => Failure::Retry(e),
            _ => Failure::Final(e),
        }
    }
}

/// The pause before retry number `n` (0-based): 500ms, then doubling (exponential, up to
/// 32s), or 500ms each time (fixed).
pub(crate) fn backoff(b: Backoff, n: u32) -> Duration {
    match b {
        Backoff::Fixed => Duration::from_millis(500),
        Backoff::Exponential => Duration::from_millis(500u64.saturating_mul(1 << n.min(6))),
    }
}

/// How one tool call is bounded and repeated: `tools.<name>.timeout` bounds each
/// attempt, and `retries` (default 0) more attempts follow a failure, with exponential
/// backoff. The step's deadline (`cx.deadline`) bounds everything, retries and pauses
/// included, and `cx.cancel` stops at once.
///
/// [`FileTools`](crate::FileTools) applies the policy of every tool it runs. For tools
/// the app (or the server's `provide:`) supplies, the caller applies it with
/// [`CallPolicy::run`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallPolicy {
    /// One attempt; `None`: only the step's deadline.
    pub timeout: Option<Duration>,
    /// Attempts after the first.
    pub retries: u32,
}

impl CallPolicy {
    /// The policy a tool declares.
    pub fn of(decl: &ToolDecl) -> Self {
        CallPolicy { timeout: decl.timeout.map(|d| d.duration()), retries: decl.retries }
    }

    /// Run `call` until it succeeds, at most `1 + retries` times. Each attempt gets a
    /// copy of `cx` with `attempt` set (1-based) and the deadline of that attempt. A
    /// `Failed` or `Timeout` error is retried; any other error, cancellation, or a step
    /// deadline too close for the next pause ends the call with the last error.
    pub async fn run<T, F, Fut>(&self, cx: &Cx, mut call: F) -> Result<T, HostError>
    where
        F: FnMut(Cx) -> Fut,
        Fut: Future<Output = Result<T, HostError>>,
    {
        self.run_classified(cx, "call", move |c| {
            let fut = call(c);
            async move { fut.await.map_err(Failure::from) }
        })
        .await
    }

    /// [`run`](Self::run), with the attempt deciding whether its failure is worth
    /// another attempt. `what` names the call in logs.
    pub(crate) async fn run_classified<T, F, Fut>(&self, cx: &Cx, what: &str, mut call: F) -> Result<T, HostError>
    where
        F: FnMut(Cx) -> Fut,
        Fut: Future<Output = Result<T, Failure>>,
    {
        let mut n = 0;
        loop {
            let acx = self.attempt_cx(cx, n + 1);
            match guard(&acx, call(acx.clone())).await {
                Ok(v) => return Ok(v),
                Err(Failure::Final(e)) => return Err(e),
                Err(Failure::Retry(e)) => {
                    let pause = backoff(Backoff::Exponential, n);
                    let out_of_time = cx.remaining().is_some_and(|left| left <= pause);
                    if n >= self.retries || out_of_time || cx.is_cancelled() {
                        return Err(e);
                    }
                    tracing::warn!(what, attempt = n + 1, error = %e, "call failed; retrying");
                    tokio::select! {
                        _ = cx.cancel.cancelled() => return Err(HostError::Cancelled),
                        _ = tokio::time::sleep(pause) => {}
                    }
                    n += 1;
                }
            }
        }
    }

    /// The context of attempt `n`: its deadline is the sooner of the step's and the
    /// policy's timeout from now.
    fn attempt_cx(&self, cx: &Cx, n: u32) -> Cx {
        let mut acx = cx.clone();
        acx.attempt = n;
        if let Some(t) = self.timeout {
            let now = Instant::now();
            let ends = now + t;
            if cx.deadline.is_none_or(|d| ends < d) {
                acx.deadline = Some(ends);
                let unix_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default() + t;
                acx.deadline_ms = Some(unix_ms.as_millis() as u64);
            }
        }
        acx
    }
}

/// Run one attempt under its context: cancellation is final, the deadline a timeout.
async fn guard<T>(cx: &Cx, fut: impl Future<Output = Result<T, Failure>>) -> Result<T, Failure> {
    if cx.is_cancelled() {
        return Err(Failure::Final(HostError::Cancelled));
    }
    let deadline = cx.deadline;
    if deadline.is_some_and(|d| d <= Instant::now()) {
        return Err(Failure::Retry(HostError::Timeout));
    }
    let expire = async move {
        match deadline {
            Some(d) => tokio::time::sleep_until(tokio::time::Instant::from_std(d)).await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        biased;
        _ = cx.cancel.cancelled() => Err(Failure::Final(HostError::Cancelled)),
        _ = expire => Err(Failure::Retry(HostError::Timeout)),
        r = fut => r,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use agenz_model::{RunId, StepId};
    use rstest::rstest;

    use super::*;

    fn cx() -> Cx {
        Cx::new(RunId::new(), StepId::new("s"))
    }

    /// `fail_first` attempts fail with `error`, then one succeeds: the attempts made and
    /// the outcome.
    #[rstest]
    #[case::no_retries_by_default(0, 1, HostError::failed("x"), 1, false)]
    #[case::retried_until_success(2, 2, HostError::failed("x"), 3, true)]
    #[case::retries_exhausted(1, 5, HostError::failed("x"), 2, false)]
    #[case::timeouts_are_retried(1, 1, HostError::Timeout, 2, true)]
    #[case::unknown_tools_are_not(3, 1, HostError::NotRegistered { what: "tool".into(), name: "t".into() }, 1, false)]
    #[tokio::test(start_paused = true)]
    async fn attempts_made(
        #[case] retries: u32,
        #[case] fail_first: u32,
        #[case] error: HostError,
        #[case] attempts: u32,
        #[case] ok: bool,
    ) {
        let n = Arc::new(AtomicU32::new(0));
        let policy = CallPolicy { timeout: None, retries };
        let got = policy
            .run(&cx(), |c| {
                let n = n.clone();
                let error = error.clone();
                async move {
                    let i = n.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(c.attempt, i + 1);
                    if i < fail_first { Err(error) } else { Ok(i) }
                }
            })
            .await;
        assert_eq!(n.load(Ordering::SeqCst), attempts);
        assert_eq!(got.is_ok(), ok, "{got:?}");
    }

    /// The policy's timeout bounds each attempt, the step's deadline all of them.
    #[rstest]
    #[case::per_attempt(Some(Duration::from_millis(100)), None, 3)]
    #[case::step_deadline_first(Some(Duration::from_secs(5)), Some(Duration::from_millis(100)), 1)]
    #[tokio::test(start_paused = true)]
    async fn timeouts(#[case] timeout: Option<Duration>, #[case] deadline: Option<Duration>, #[case] attempts: u32) {
        let n = Arc::new(AtomicU32::new(0));
        let mut c = cx();
        c.deadline = deadline.map(|d| Instant::now() + d);
        let policy = CallPolicy { timeout, retries: 2 };
        let got: Result<(), _> = policy
            .run(&c, |_| {
                n.fetch_add(1, Ordering::SeqCst);
                std::future::pending()
            })
            .await;
        assert_eq!(got, Err(HostError::Timeout));
        assert_eq!(n.load(Ordering::SeqCst), attempts);
    }

    #[tokio::test]
    async fn cancellation_is_final() {
        let c = cx();
        c.cancel.cancel();
        let policy = CallPolicy { timeout: None, retries: 3 };
        let got: Result<(), _> = policy.run(&c, |_| async { Err(HostError::failed("x")) }).await;
        assert_eq!(got, Err(HostError::Cancelled));
    }
}
