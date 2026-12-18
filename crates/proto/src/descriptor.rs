//! The compiled descriptor sets of the apollo schema, one per service.

/// Self-contained `FileDescriptorSet` covering the shared and legacy messages
/// and the `apollo.legacy.v1.Inference` service only. Register this with `tonic_reflection` on the apollo
/// server so tools like `grpcurl` discover `Inference` — and not `Webhook`.
pub const INFERENCE_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/inference_descriptor.bin"));

/// Self-contained `FileDescriptorSet` covering the shared messages and the
/// `apollo.v1.Tasks` service only.
pub const TASKS_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/tasks_descriptor.bin"));

/// Self-contained `FileDescriptorSet` covering the shared messages and the
/// `apollo.v1.Catalog` service only.
pub const CATALOG_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/catalog_descriptor.bin"));

/// Self-contained `FileDescriptorSet` covering the `Blocklist` service and its
/// messages only (it uses none of the shared ones). The apollo server registers it next to
/// [`INFERENCE_DESCRIPTOR_SET`].
pub const BLOCKLIST_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/blocklist_descriptor.bin"));

/// Self-contained `FileDescriptorSet` covering the shared messages and the
/// `Webhook` service only. Register this on a webhook *receiver* so its reflection
/// advertises `Webhook` — and not `Inference`.
pub const WEBHOOK_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/webhook_descriptor.bin"));
