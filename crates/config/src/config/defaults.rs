//! Default values for optional config fields.
//!
//! Referenced from the config types via `#[serde(default = "crate::config::defaults::...")]` and
//! mirrored in the `Default` impls beside them, so a missing field and a missing
//! section resolve to the same value.

use apollo_domain::Aggregation;
use apollo_domain::model::DeviceSpec;

pub(crate) fn endpoint() -> String {
    "0.0.0.0".to_string()
}
pub(crate) fn port() -> u16 {
    8080
}
pub(crate) fn global_max_concurrent() -> u32 {
    20
}
pub(crate) fn idle_timeout() -> u32 {
    300
}
pub(crate) fn log_level() -> String {
    "info".to_string()
}
pub(crate) fn device() -> DeviceSpec {
    DeviceSpec::Auto
}
pub(crate) fn enabled() -> bool {
    true
}
pub(crate) fn cache_enabled() -> bool {
    true
}
pub(crate) fn auth_enabled() -> bool {
    true
}
pub(crate) fn model_max_concurrent() -> u32 {
    8
}
pub(crate) fn timeout() -> u32 {
    30
}
pub(crate) fn trigger_threshold() -> f32 {
    0.85
}
pub(crate) fn confirm_window() -> f64 {
    0.25
}

pub(crate) fn aggregation() -> Aggregation {
    Aggregation::Mean
}
pub(crate) fn sqlite_path() -> String {
    "apollo.db".to_string()
}
pub(crate) fn wal() -> bool {
    true
}
pub(crate) fn database_timeout() -> u32 {
    30
}
pub(crate) fn busy_timeout() -> u32 {
    5000
}
pub(crate) fn sqlite_max_connections() -> u32 {
    5
}
pub(crate) fn pg_port() -> u16 {
    5432
}
pub(crate) fn pg_max_connections() -> u32 {
    10
}

// --- app memory / backpressure + fetch limits + webhook redelivery ---

pub(crate) fn max_memory() -> String {
    "4gb".to_string()
}
pub(crate) fn max_pending() -> u32 {
    1024
}
pub(crate) fn max_pending_bulk() -> u32 {
    1024
}
pub(crate) fn max_wait() -> String {
    "24h".to_string()
}
pub(crate) fn max_download() -> String {
    "512mb".to_string()
}
pub(crate) fn connect_timeout() -> u32 {
    10
}
pub(crate) fn read_timeout() -> u32 {
    30
}
pub(crate) fn download_timeout() -> u32 {
    600
}
pub(crate) fn upload_idle_timeout() -> u32 {
    60
}
pub(crate) fn max_video_seconds() -> u32 {
    3600
}
pub(crate) fn block_private_ips() -> bool {
    true
}
pub(crate) fn allowed_schemes() -> Vec<String> {
    vec!["http".to_string(), "https".to_string()]
}
pub(crate) fn allow_local_files() -> bool {
    false
}
pub(crate) fn local_roots() -> Vec<String> {
    Vec::new()
}
pub(crate) fn max_pixels() -> u64 {
    50_000_000
}
pub(crate) fn redelivery_secs() -> u32 {
    60
}
pub(crate) fn lease_secs() -> u32 {
    30
}
pub(crate) fn max_retries() -> u32 {
    3
}

pub(crate) fn metrics_endpoint() -> String {
    "127.0.0.1".to_string()
}

pub(crate) fn metrics_port() -> u16 {
    9464
}

pub(crate) fn health_port() -> u16 {
    9465
}

pub(crate) fn drain_timeout_secs() -> u32 {
    15
}

pub(crate) fn max_connection_age_grace_secs() -> u32 {
    apollo_domain::MAX_WAIT_SECONDS
}

pub(crate) fn degraded_at() -> f64 {
    0.9
}

pub(crate) fn max_text() -> String {
    "100kb".to_string()
}

/// tonic's own decoding limit.
pub(crate) fn max_request_bytes() -> String {
    "4mb".to_string()
}

pub(crate) fn max_subject_parts() -> u32 {
    300
}

pub(crate) fn max_subject_bytes() -> String {
    "1mb".to_string()
}

pub(crate) fn blocklist_poll_secs() -> u32 {
    2
}

pub(crate) fn blocklist_max_entries() -> u64 {
    5_000_000
}

pub(crate) fn judge_max_queued() -> u32 {
    64
}

pub(crate) fn judge_default_deadline_seconds() -> u32 {
    600
}

pub(crate) fn judge_max_deadline_seconds() -> u32 {
    3600
}
