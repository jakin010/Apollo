//! `apollo`: binary entrypoint. Parses the CLI and dispatches to `start`,
//! `stop`, `status`, `reload`, `drain`, `config`, `policy`, `judge`,
//! `calibrate`, `hash`, `keygen`, `token`, `revoke`, `publish-key` or
//! `accept-secret`. Each subcommand owns its own setup (the server builds a
//! Tokio runtime; `config`/`stop` are synchronous).
//!
//! - `auth`       — signing keys, tokens and revocations
//! - `cli`        — one file or folder per subcommand
//! - `daemon`     — running in the background: pid file, signals
//! - `ext`        — methods on other crates' types
//! - `monitoring` — health checks, the HAProxy agent, metrics, allow lists
//! - `status`     — the status socket and what `status` prints

mod auth;
mod cli;
mod daemon;
mod ext;
mod monitoring;
mod status;
#[cfg(test)]
mod testing;

use clap::Parser;

// glibc and macOS's malloc give candle's large tensor buffers back to the
// kernel and fault them in again.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    // Before anything opens a TLS connection, e.g. storage over wss://.
    apollo_server::install_crypto_provider();
    if let Err(e) = cli::Cli::parse().run() {
        // `{:#}` renders the full anyhow context chain.
        eprintln!("apollo: {e:#}");
        std::process::exit(Failure::from(&e).code());
    }
}

/// What kind of error ended the process, which its exit code tells
/// operators and launchd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    /// The config, or a device it names, can't be used: `EX_CONFIG` (78).
    Config,
    /// Any other fatal error (1).
    Fatal,
}

impl Failure {
    const fn code(self) -> i32 {
        match self {
            Self::Config => 78,
            Self::Fatal => 1,
        }
    }
}

impl From<&anyhow::Error> for Failure {
    /// A config error anywhere in the chain makes it [`Failure::Config`]: a
    /// failed load or validation, or the startup device check.
    fn from(error: &anyhow::Error) -> Self {
        let config = error.chain().any(|cause| {
            cause.is::<apollo_config::ConfigError>()
                || matches!(
                    cause.downcast_ref::<apollo_engine::EngineError>(),
                    Some(apollo_engine::EngineError::Config(_))
                )
        });
        if config { Self::Config } else { Self::Fatal }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::Context;
    use apollo_config::ConfigError;
    use apollo_engine::EngineError;

    use super::Failure;

    #[test]
    fn a_config_error_under_context_exits_78() {
        let error = Err::<(), _>(ConfigError::Parse("bad".into()))
            .context("loading config")
            .unwrap_err();
        assert_eq!(Failure::from(&error), Failure::Config);
        assert_eq!(Failure::Config.code(), 78);
    }

    #[test]
    fn the_engines_config_error_exits_78() {
        let error = anyhow::Error::new(EngineError::Config("model 'm': no cuda".into()))
            .context("starting");
        assert_eq!(Failure::from(&error), Failure::Config);
    }

    #[test]
    fn another_engine_error_exits_1() {
        let error = anyhow::Error::new(EngineError::WorkerGone);
        assert_eq!(Failure::from(&error), Failure::Fatal);
        assert_eq!(Failure::Fatal.code(), 1);
    }

    #[test]
    fn a_message_that_mentions_config_exits_1() {
        let error = anyhow::anyhow!("configuration error: config is invalid");
        assert_eq!(Failure::from(&error), Failure::Fatal);
    }

    #[test]
    fn an_io_error_under_context_exits_1() {
        let error = Err::<(), _>(std::io::Error::from(std::io::ErrorKind::AddrInUse))
            .context("binding 127.0.0.1:1")
            .unwrap_err();
        assert_eq!(Failure::from(&error), Failure::Fatal);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    mod allocator {
        use std::ffi::c_void;

        // In mimalloc's C library, which the `mimalloc` crate links; its Rust
        // binding is behind the crate's `extended` feature.
        unsafe extern "C" {
            fn mi_is_in_heap_region(p: *const c_void) -> bool;
        }

        #[test]
        fn mimalloc_is_the_global_allocator() {
            let boxed = Box::new([0u8; 64]);
            let ptr = (&raw const *boxed).cast::<c_void>();
            // SAFETY: only reads the address; `boxed` outlives the call.
            assert!(unsafe { mi_is_in_heap_region(ptr) });
            // SAFETY: a plain malloc of 64 bytes, freed below.
            let system = unsafe { libc::malloc(64) };
            assert!(!system.is_null());
            // SAFETY: only reads the address, before it is freed.
            let in_mimalloc = unsafe { mi_is_in_heap_region(system) };
            // SAFETY: from libc::malloc above, freed once.
            unsafe { libc::free(system) };
            assert!(
                !in_mimalloc,
                "memory from the system malloc counts as mimalloc's"
            );
        }
    }
}
