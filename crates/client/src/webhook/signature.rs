use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tonic::Status;
use tonic::codegen::http;

use apollo_proto::WebhookSecret;
use apollo_proto::webhook_signature::{SIGNATURE_HEADER, SignedHeaders, TIMESTAMP_HEADER};

/// The shared secret deliveries are signed with, and how far a signed timestamp
/// may be from this machine's clock.
#[derive(Clone)]
pub(super) struct Signature {
    pub(super) secret: WebhookSecret,
    pub(super) tolerance: Duration,
}

impl Signature {
    /// The signature headers, as far as they can be checked before the body
    /// is read.
    pub(super) fn headers(&self, headers: &http::HeaderMap) -> Result<SignedHeaders, Status> {
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        SignedHeaders::parse(
            header(SIGNATURE_HEADER),
            header(TIMESTAMP_HEADER),
            unix_now(),
            self.tolerance,
        )
        .map_err(|e| Status::unauthenticated(e.to_string()))
    }

    /// Verify the single gRPC message in `body` against its headers.
    pub(super) fn check(&self, headers: &SignedHeaders, body: &[u8]) -> Result<(), Status> {
        let payload = grpc_message(body).ok_or_else(|| {
            Status::unauthenticated("cannot verify a compressed or malformed webhook request")
        })?;
        self.secret
            .verify(headers, payload)
            .map_err(|e| Status::unauthenticated(e.to_string()))
    }
}

/// The message bytes of a unary gRPC request body: exactly one uncompressed
/// frame (1-byte compression flag, 4-byte big-endian length, message).
pub(super) fn grpc_message(body: &[u8]) -> Option<&[u8]> {
    let (header, message) = body.split_at_checked(5)?;
    if header[0] != 0 {
        return None;
    }
    let len = u32::from_be_bytes(header[1..5].try_into().ok()?) as usize;
    (message.len() == len).then_some(message)
}

pub(super) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
