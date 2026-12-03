//! Re-exports the gRPC types generated from the `apollo.v1` protobuf package.
//!
//! The schema is split across four files — `common.proto` (shared messages and
//! enums), `inference.proto` (the `Inference` service), `blocklist.proto` (the
//! `Blocklist` service) and `webhook.proto` (the `Webhook` service) — but all
//! share the `apollo.v1` package, so the generated code lands in a single
//! module: the message types plus `inference_server` / `inference_client`,
//! `blocklist_server` / `blocklist_client` and `webhook_server` /
//! `webhook_client`.
//!
//! - `descriptor` — the compiled descriptor set of each service
//! - `webhook`    — signing and checking webhook deliveries

tonic::include_proto!("apollo.v1");

mod descriptor;
mod webhook;

pub use descriptor::*;
pub use webhook::{EmptySecret, WebhookSecret, webhook_signature};

/// The well-known timestamp type the messages use.
pub use prost_types::Timestamp;
