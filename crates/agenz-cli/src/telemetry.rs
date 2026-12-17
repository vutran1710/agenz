//! Logging and OpenTelemetry export.
//!
//! Logs go to stderr, filtered by `AGENZ_LOG` (default `warn`). With the `otel`
//! feature (on by default), spans are exported over OTLP/HTTP when
//! `OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`) is set. The
//! engine emits one span per run, step, model attempt and host callback.

use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

/// Flushes exported spans when dropped.
pub struct Guard {
    #[cfg(feature = "otel")]
    provider: Option<opentelemetry_sdk::trace::SdkTracerProvider>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        #[cfg(feature = "otel")]
        if let Some(p) = self.provider.take() {
            let _ = p.shutdown();
        }
    }
}

/// Whether an OTLP endpoint is configured.
pub fn otlp_configured() -> bool {
    ["OTEL_EXPORTER_OTLP_ENDPOINT", "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| !v.is_empty()))
}

fn log_filter() -> EnvFilter {
    EnvFilter::try_from_env("AGENZ_LOG").unwrap_or_else(|_| EnvFilter::new("warn"))
}

/// Install the subscriber. Keep the guard alive until exit.
pub fn init() -> Guard {
    let fmt = tracing_subscriber::fmt::layer().with_writer(std::io::stderr).with_filter(log_filter());
    #[cfg(feature = "otel")]
    if otlp_configured() {
        use opentelemetry::trace::TracerProvider as _;
        match opentelemetry_otlp::SpanExporter::builder().with_http().build() {
            Ok(exporter) => {
                let resource = opentelemetry_sdk::Resource::builder().with_service_name("agenz").build();
                let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
                    .with_batch_exporter(exporter)
                    .with_resource(resource)
                    .build();
                let otel = tracing_opentelemetry::layer()
                    .with_tracer(provider.tracer("agenz"))
                    .with_filter(EnvFilter::new("info"));
                let _ = tracing_subscriber::registry().with(fmt).with(otel).try_init();
                return Guard { provider: Some(provider) };
            }
            Err(e) => eprintln!("warning: OpenTelemetry export disabled: {e}"),
        }
    }
    let _ = tracing_subscriber::registry().with(fmt).try_init();
    Guard {
        #[cfg(feature = "otel")]
        provider: None,
    }
}
