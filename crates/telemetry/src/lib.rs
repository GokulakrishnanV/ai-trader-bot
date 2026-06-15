//! Telemetry initialisation. Call [`init`] once at startup before any logging.

use tracing_subscriber::{fmt, EnvFilter};

/// Initialise structured JSON logging via `tracing`.
///
/// # Arguments
/// * `default_filter` — a tracing filter directive string (e.g. `"info"`) used when
///   the `RUST_LOG` environment variable is absent.
pub fn init(default_filter: &str) {
    fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(default_filter)),
        )
        .init();
}
