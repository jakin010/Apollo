//! Re-exports the gRPC types generated from the `apollo.v1` and
//! `apollo.legacy.v1` protobuf packages.
//!
//! The schema is split across seven files: `common.proto` (shared messages and
//! enums), `tasks.proto` (the `Tasks` service), `catalog.proto` (the `Catalog`
//! service), `blocklist.proto` (the `Blocklist` service) and `webhook.proto`
//! (the `Webhook` service) in package `apollo.v1`, and `legacy/common.proto` (the
//! item-era `Task`, `ModelResult`, ...) and `legacy/inference.proto` (the
//! `Inference` service) in package `apollo.legacy.v1`. The `apollo.v1` types
//! sit at the crate root; the `apollo.legacy.v1` types, `inference_server` and
//! `inference_client` included, sit in [`legacy`].
//!
//! - `descriptor` — the compiled descriptor set of each service
//! - `webhook`    — signing and checking webhook deliveries

// prost writes references between packages as `super::` paths that follow the
// package nesting, so the generated modules nest the same way.
mod apollo {
    pub(crate) mod v1 {
        tonic::include_proto!("apollo.v1");
    }

    pub(crate) mod legacy {
        pub mod v1 {
            tonic::include_proto!("apollo.legacy.v1");
        }
    }
}

mod descriptor;
mod webhook;

pub use apollo::legacy::v1 as legacy;
pub use apollo::v1::*;
pub use descriptor::*;
pub use webhook::{EmptySecret, WebhookSecret, webhook_signature};

/// The well-known timestamp type the messages use.
pub use prost_types::Timestamp;
