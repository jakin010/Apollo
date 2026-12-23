use tracing_subscriber::{EnvFilter, fmt};

/// Warnings and errors go to stderr, or what `RUST_LOG` says.
pub(in crate::cli) fn init_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}
