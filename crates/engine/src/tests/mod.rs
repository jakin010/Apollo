//! Engine-level tests against a real SQLite store. No model is ever loaded: these
//! cover lifecycle paths (recovery, cancellation, cleanup) that run without
//! inference. Those with several instances ([`multi_instance`]) need SurrealDB.

mod admission;
mod blocklist;
mod cache;
mod cancel;
mod catalog;
mod cleanup;
mod config_revision;
mod content_hash;
mod delete;
mod device;
mod downloads;
mod drain;
mod drain_webhooks;
mod label_fetch;
mod late_runner;
mod lease;
mod load;
mod metrics;
mod multi_instance;
mod pipeline;
mod reload;
mod request_id;
mod shutdown;
mod status;
mod storage_failures;
mod triggers;
mod watch;
mod webhooks;
