use tracing_subscriber::EnvFilter;

/// Installs the global `tracing` subscriber that writes to stderr.
///
/// `RUST_LOG` overrides the default level (`info`, or `debug` when `verbose`). Safe to call
/// more than once: later calls are ignored, which keeps tests that share a process simple.
pub fn init_tracing(verbose: bool) {
    let default = if verbose { "debug" } else { "info" };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}
