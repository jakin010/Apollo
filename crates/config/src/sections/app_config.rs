use apollo_domain::model::DeviceSpec;
use serde::{Deserialize, Deserializer, Serialize};

use crate::config::defaults;
use crate::values::{Duration, size_or_default};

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
    /// How many of those may be bulk work; without it half of
    /// `max_concurrent`. Read it with [`AppConfig::max_concurrent_bulk`].
    #[serde(default)]
    pub max_concurrent_bulk: Option<u32>,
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
    /// Max interactive items queued or in-flight before submissions are
    /// rejected with RESOURCE_EXHAUSTED (backpressure). `0` disables the
    /// limit.
    #[serde(default = "crate::config::defaults::max_pending")]
    pub max_pending: u32,
    /// Like `max_pending`, for bulk work.
    #[serde(default = "crate::config::defaults::max_pending_bulk")]
    pub max_pending_bulk: u32,
    /// How long a Classify may take, waiting included, from when it is
    /// accepted until it fails (e.g. `24h`; at least a minute). Read it with
    /// [`AppConfig::max_wait`].
    #[serde(
        default = "crate::config::defaults::max_wait",
        deserialize_with = "app_max_wait"
    )]
    pub max_wait: String,
    /// Max times a failed item is retried before it is marked failed. `0` disables
    /// retries.
    #[serde(default = "crate::config::defaults::max_retries")]
    pub max_retries: u32,
    /// The device models without `[models.x].device` run on: `auto`, `cpu`,
    /// `metal`, `metal:N`, `cuda` or `cuda:N`. `auto` picks CUDA, then Metal,
    /// then the CPU; any other device opens as named or fails.
    #[serde(
        default = "crate::config::defaults::device",
        deserialize_with = "app_device"
    )]
    pub device: DeviceSpec,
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
    /// Seconds a stop then waits for the calls still open and the tasks
    /// running here before it cuts the calls and hands the tasks back (at
    /// most 3600; `0` = no limit: a stop waits as long as the calls and the
    /// tasks take, unless a second signal forces it).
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

    /// `max_wait` parsed. `validate` rejects a value that doesn't parse;
    /// unvalidated, it gives the default of a day.
    pub fn max_wait(&self) -> std::time::Duration {
        self.max_wait
            .parse::<Duration>()
            .map_or(std::time::Duration::from_hours(24), Into::into)
    }

    /// The most bulk tasks that run at once: the value set, or half of
    /// `max_concurrent`, at least 1.
    pub fn max_concurrent_bulk(&self) -> u32 {
        self.max_concurrent_bulk
            .unwrap_or_else(|| (self.max_concurrent / 2).max(1))
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            endpoint: defaults::endpoint(),
            port: defaults::port(),
            cache_dir: None,
            max_concurrent: defaults::global_max_concurrent(),
            max_concurrent_bulk: None,
            idle_timeout: defaults::idle_timeout(),
            log_level: defaults::log_level(),
            config_file: None,
            max_memory: defaults::max_memory(),
            max_pending: defaults::max_pending(),
            max_pending_bulk: defaults::max_pending_bulk(),
            max_wait: defaults::max_wait(),
            max_retries: defaults::max_retries(),
            device: defaults::device(),
            node_id: None,
            drain_delay_secs: 0,
            drain_timeout_secs: defaults::drain_timeout_secs(),
            max_connection_age_secs: 0,
            max_connection_age_grace_secs: defaults::max_connection_age_grace_secs(),
        }
    }
}

/// Reads `[app].device`, with an error that names the key.
fn app_device<'de, D: Deserializer<'de>>(deserializer: D) -> Result<DeviceSpec, D::Error> {
    let text = String::deserialize(deserializer)?;
    text.parse()
        .map_err(|error| serde::de::Error::custom(format!("`[app].device`: {error}")))
}

/// Reads `[app].max_wait`, with an error that names the key: a bare number is
/// no text.
fn app_max_wait<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    String::deserialize(deserializer).map_err(|error| {
        // toml ends its message with a line break.
        let error = error.to_string();
        serde::de::Error::custom(format!(
            "`app.max_wait`: {}; write it as text with a unit, such as \"24h\"",
            error.trim_end()
        ))
    })
}
