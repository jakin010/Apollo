//! Engine-level tests against a real SQLite store. No model is ever loaded: these
//! cover lifecycle paths (recovery, cancellation, cleanup) that run without
//! inference.

mod admission;
mod blocklist;
mod cache;
mod cancel;
mod catalog;
mod cleanup;
mod config_revision;
mod content_hash;
mod delete;
mod downloads;
mod drain;
mod drain_webhooks;
mod late_runner;
mod lease;
mod load;
mod metrics;
mod pipeline;
mod reload;
mod request_id;
mod shutdown;
mod status;
mod storage_failures;
mod triggers;
mod watch;
mod webhooks;
