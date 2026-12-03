use serde::{Deserialize, Serialize};

use crate::config::defaults;
use crate::values::size_or_default;

/// `[app]` — application-wide settings.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    #[serde(default = "crate::config::defaults::endpoint")]
    pub endpoint: String,
    #[serde(default = "crate::config::defaults::port")]
    pub port: u16,
    #[serde(default)]
    pub cache_dir: Option<String>,
    /// Global ceiling on concurrent in-flight inferences (VRAM budget).
    #[serde(default = "crate::config::defaults::global_max_concurrent")]
    pub max_concurrent: u32,
    /// Seconds a model stays resident while idle before being unloaded, unless
    /// the model sets `keep_in_memory`.
    #[serde(default = "crate::config::defaults::idle_timeout")]
    pub idle_timeout: u32,
    /// Log verbosity: one of `trace`, `debug`, `info`, `warn`, `error`. The
    /// `RUST_LOG` environment variable, if set, overrides this at startup.
    #[serde(default = "crate::config::defaults::log_level")]
    pub log_level: String,
    /// Canonical path the running daemon treats as authoritative (for writes and
    /// reloads). Does not locate the file initially — that's `--config` or the
    /// built-in default in [`crate::Config::default_path`].
    #[serde(default)]
    pub config_file: Option<String>,
    /// Soft ceiling on process memory (e.g. `4gb`, `512mb`; `0` = off): the
    /// physical footprint on macOS (including Metal buffers), resident set size
    /// elsewhere.
    /// New work is rejected with RESOURCE_EXHAUSTED while usage is above this.
    #[serde(default = "crate::config::defaults::max_memory")]
    pub max_memory: String,
    /// Max items queued or in-flight before submissions are rejected with
    /// RESOURCE_EXHAUSTED (backpressure). `0` disables the limit.
    #[serde(default = "crate::config::defaults::max_pending")]
    pub max_pending: u32,
    /// Max times a failed item is retried before it is marked failed. `0` disables
    /// retries.
    #[serde(default = "crate::config::defaults::max_retries")]
    pub max_retries: u32,
    /// Compute backend for the model workers. `auto` picks CUDA → Metal → CPU.
    #[serde(default)]
    pub device: DevicePreference,
    /// This instance's name among instances sharing one database (letters,
    /// digits, `.`, `_`, `-`; at most 64). Its node-local inputs (uploads,
    /// local files) stay with this name. Defaults to an id kept in the state
    /// directory, one per upload directory.
    #[serde(default)]
    pub node_id: Option<String>,
    /// Seconds a stop keeps serving after it begins, while load balancers
    /// see the instance unready and stop sending it work (at most 3600).
    #[serde(default)]
    pub drain_delay_secs: u32,
    /// Seconds a stop then waits for the calls still open before it cuts
    /// them (at most 3600; `0` = no limit).
    #[serde(default = "crate::config::defaults::drain_timeout_secs")]
    pub drain_timeout_secs: u32,
    /// Seconds a gRPC connection stays open before it is told to finish
    /// (GOAWAY), give or take 10%, so its client reconnects, perhaps to
    /// another instance (`0` = off).
    #[serde(default)]
    pub max_connection_age_secs: u32,
    /// Seconds the calls still open on such a connection then get before it
    /// is cut (at least 300, the longest `wait_seconds`).
    #[serde(default = "crate::config::defaults::max_connection_age_grace_secs")]
    pub max_connection_age_grace_secs: u32,
}

impl AppConfig {
    /// `max_memory` parsed to bytes; `None` means no limit. `validate` rejects
    /// a value that doesn't parse; unvalidated, it gives the default cap.
    pub fn max_memory_bytes(&self) -> Option<u64> {
        size_or_default(&self.max_memory, defaults::max_memory)
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            endpoint: defaults::endpoint(),
            port: defaults::port(),
            cache_dir: None,
            max_concurrent: defaults::global_max_concurrent(),
            idle_timeout: defaults::idle_timeout(),
            log_level: defaults::log_level(),
            config_file: None,
            max_memory: defaults::max_memory(),
            max_pending: defaults::max_pending(),
            max_retries: defaults::max_retries(),
            device: DevicePreference::Auto,
            node_id: None,
            drain_delay_secs: 0,
            drain_timeout_secs: defaults::drain_timeout_secs(),
            max_connection_age_secs: 0,
            max_connection_age_grace_secs: defaults::max_connection_age_grace_secs(),
        }
    }
}

/// Which compute backend to run models on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DevicePreference {
    /// The best backend that initializes: CUDA, then Metal, then CPU.
    #[default]
    Auto,
    /// Always the CPU, even when a GPU is available.
    Cpu,
    /// Metal (macOS); falls back to CPU if it cannot be initialized.
    Metal,
    /// CUDA (`cuda` builds); falls back to CPU if it cannot be initialized.
    Cuda,
}
