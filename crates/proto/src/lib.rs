//! Re-exports the gRPC types generated from the `apollo.v1` protobuf package.
//!
//! The schema is split across five files: `common.proto` (shared messages and
//! enums), `tasks.proto` (the `Tasks` service), `catalog.proto` (the `Catalog`
//! service), `blocklist.proto` (the `Blocklist` service) and `webhook.proto`
//! (the `Webhook` service).
//!
//! - `descriptor` — the compiled descriptor set of each service
//! - `webhook`    — signing and checking webhook deliveries

mod apollo {
    pub(crate) mod v1 {
        tonic::include_proto!("apollo.v1");
    }
}

mod descriptor;
mod webhook;

pub use apollo::v1::*;
pub use descriptor::*;
pub use webhook::{EmptySecret, WebhookSecret, webhook_signature};

/// The well-known timestamp type the messages use.
pub use prost_types::Timestamp;
