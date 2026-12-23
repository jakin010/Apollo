use tonic::Status;
use tonic::metadata::MetadataValue;

/// Response metadata on an overloaded refusal: `queue`, `memory`, `model`,
/// `bulk` or `judge`.
pub(crate) const OVERLOADED_HEADER: &str = "apollo-overloaded";

pub(crate) trait StatusExt {
    /// A size-limit refusal. Every instance would refuse it too, so it tells gRPC
    /// retry policies not to retry (`grpc-retry-pushback-ms: -1`).
    fn too_large(message: String) -> Self;

    /// Something failed on the server's side: internal, and logged.
    fn failed(message: String) -> Self;
}

impl StatusExt for Status {
    fn too_large(message: String) -> Self {
        let mut status = Self::resource_exhausted(message);
        status
            .metadata_mut()
            .insert("grpc-retry-pushback-ms", MetadataValue::from_static("-1"));
        status
    }

    fn failed(message: String) -> Self {
        tracing::error!(error = %message, "a request failed on the server's side");
        Self::internal(message)
    }
}
