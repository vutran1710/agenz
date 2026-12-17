//! Prometheus metrics, rendered in the text exposition format (0.0.4).

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;

const BUCKETS: [f64; 13] = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 120.0];

#[derive(Default)]
struct Histogram {
    counts: [u64; BUCKETS.len()],
    sum: f64,
    count: u64,
}

impl Histogram {
    fn observe(&mut self, v: f64) {
        for (i, b) in BUCKETS.iter().enumerate() {
            if v <= *b {
                self.counts[i] += 1;
            }
        }
        self.sum += v;
        self.count += 1;
    }
}

#[derive(Default)]
struct Inner {
    http: BTreeMap<(String, String, u16), u64>,
    started: BTreeMap<String, u64>,
    ended: BTreeMap<(String, &'static str), u64>,
    rejected: BTreeMap<String, u64>,
    cancelled: BTreeMap<String, u64>,
    active: BTreeMap<String, i64>,
    queued: BTreeMap<String, i64>,
    duration: BTreeMap<String, Histogram>,
}

/// Server metrics. Cheap enough to update on every request and run.
#[derive(Default)]
pub struct Metrics {
    inner: Mutex<Inner>,
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

impl Metrics {
    fn with<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut g)
    }

    pub fn http(&self, method: &str, route: &str, status: u16) {
        self.with(|m| *m.http.entry((method.to_string(), route.to_string(), status)).or_default() += 1);
    }

    pub fn queued(&self, agent: &str, delta: i64) {
        self.with(|m| *m.queued.entry(agent.to_string()).or_default() += delta);
    }

    pub fn started(&self, agent: &str) {
        self.with(|m| {
            *m.started.entry(agent.to_string()).or_default() += 1;
            *m.active.entry(agent.to_string()).or_default() += 1;
        });
    }

    /// An invocation ended with `status` (`completed`, `paused`, `failed`, `stopped`,
    /// `error` when it could not start).
    pub fn ended(&self, agent: &str, status: &'static str, seconds: f64) {
        self.with(|m| {
            *m.ended.entry((agent.to_string(), status)).or_default() += 1;
            *m.active.entry(agent.to_string()).or_default() -= 1;
            m.duration.entry(agent.to_string()).or_default().observe(seconds);
        });
    }

    pub fn rejected(&self, agent: &str) {
        self.with(|m| *m.rejected.entry(agent.to_string()).or_default() += 1);
    }

    pub fn cancelled(&self, agent: &str) {
        self.with(|m| *m.cancelled.entry(agent.to_string()).or_default() += 1);
    }

    /// Render every metric plus the given gauges `(name, help, value)`.
    pub fn render(&self, gauges: &[(&str, &str, f64)]) -> String {
        let mut out = String::new();
        let header = |out: &mut String, name: &str, kind: &str, help: &str| {
            let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
        };
        self.with(|m| {
            header(&mut out, "agenz_http_requests_total", "counter", "HTTP requests by method, route and status.");
            for ((method, route, status), n) in &m.http {
                let _ = writeln!(
                    out,
                    "agenz_http_requests_total{{method=\"{}\",route=\"{}\",status=\"{status}\"}} {n}",
                    esc(method),
                    esc(route)
                );
            }
            header(
                &mut out,
                "agenz_runs_started_total",
                "counter",
                "Run invocations (start or resume) that began executing.",
            );
            for (agent, n) in &m.started {
                let _ = writeln!(out, "agenz_runs_started_total{{agent=\"{}\"}} {n}", esc(agent));
            }
            header(&mut out, "agenz_runs_ended_total", "counter", "Run invocations that ended, by resulting status.");
            for ((agent, status), n) in &m.ended {
                let _ = writeln!(out, "agenz_runs_ended_total{{agent=\"{}\",status=\"{status}\"}} {n}", esc(agent));
            }
            header(
                &mut out,
                "agenz_runs_rejected_total",
                "counter",
                "Runs refused with 429 because slots and queue were full.",
            );
            for (agent, n) in &m.rejected {
                let _ = writeln!(out, "agenz_runs_rejected_total{{agent=\"{}\"}} {n}", esc(agent));
            }
            header(&mut out, "agenz_runs_cancelled_total", "counter", "Cancel requests that stopped a run.");
            for (agent, n) in &m.cancelled {
                let _ = writeln!(out, "agenz_runs_cancelled_total{{agent=\"{}\"}} {n}", esc(agent));
            }
            header(&mut out, "agenz_runs_active", "gauge", "Run invocations executing now.");
            for (agent, n) in &m.active {
                let _ = writeln!(out, "agenz_runs_active{{agent=\"{}\"}} {n}", esc(agent));
            }
            header(&mut out, "agenz_runs_queued", "gauge", "Run invocations waiting for an admission slot.");
            for (agent, n) in &m.queued {
                let _ = writeln!(out, "agenz_runs_queued{{agent=\"{}\"}} {n}", esc(agent));
            }
            header(
                &mut out,
                "agenz_run_duration_seconds",
                "histogram",
                "Wall time of run invocations, queueing excluded.",
            );
            for (agent, h) in &m.duration {
                let a = esc(agent);
                for (i, b) in BUCKETS.iter().enumerate() {
                    let _ = writeln!(
                        out,
                        "agenz_run_duration_seconds_bucket{{agent=\"{a}\",le=\"{b}\"}} {}",
                        h.counts[i]
                    );
                }
                let _ = writeln!(out, "agenz_run_duration_seconds_bucket{{agent=\"{a}\",le=\"+Inf\"}} {}", h.count);
                let _ = writeln!(out, "agenz_run_duration_seconds_sum{{agent=\"{a}\"}} {}", h.sum);
                let _ = writeln!(out, "agenz_run_duration_seconds_count{{agent=\"{a}\"}} {}", h.count);
            }
        });
        for (name, help, v) in gauges {
            header(&mut out, name, "gauge", help);
            let _ = writeln!(out, "{name} {v}");
        }
        out
    }
}
