//! Webhook delivery signing, scheme `v1`.
//!
//! When `[webhook].secret` is set, every delivery carries two metadata headers:
//!
//! ```text
//! x-apollo-webhook-timestamp: <unix seconds when the delivery was sent>
//! x-apollo-webhook-signature: v1=<lowercase hex HMAC-SHA256(secret, "<timestamp>." || payload)>
//! ```
//!
//! `payload` is the protobuf-encoded `Task` exactly as sent: the gRPC message
//! bytes, without the 5-byte gRPC frame header. Binding the signature to the
//! payload means a captured delivery cannot be altered, and binding it to the
//! timestamp lets a receiver reject old deliveries replayed later.
//!
//! Receivers should verify against the raw request bytes. Where a framework only
//! exposes the decoded message, re-encode it with *deterministic* serialization
//! (fields in number order, map entries sorted by key — e.g. Go's
//! `proto.MarshalOptions{Deterministic: true}`): Apollo encodes that way, so the
//! bytes match as long as both sides use the same schema version.

use std::time::Duration;

/// Metadata header carrying the `v1=<hex>` signature.
pub const SIGNATURE_HEADER: &str = "x-apollo-webhook-signature";
/// Metadata header carrying the unix-seconds timestamp that was signed.
pub const TIMESTAMP_HEADER: &str = "x-apollo-webhook-timestamp";
/// Default maximum age (and future skew) of a delivery's timestamp.
pub const DEFAULT_TOLERANCE: Duration = Duration::from_secs(5 * 60);

pub(super) const SCHEME: &str = "v1=";

/// Why a delivery's signature was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignatureError {
    #[error("missing webhook signature or timestamp")]
    Missing,
    #[error("malformed webhook signature or timestamp")]
    Malformed,
    #[error("webhook timestamp is outside the allowed window ({age_secs}s off)")]
    Stale { age_secs: i64 },
    #[error("invalid webhook signature")]
    Mismatch,
}

/// What a delivery's two headers say, checked as far as they can be without
/// the secret and the message.
#[derive(Debug, Clone)]
pub struct SignedHeaders {
    pub(super) timestamp: i64,
    pub(super) mac: Vec<u8>,
}

impl SignedHeaders {
    /// The header values as received, checked against the receiver's current
    /// unix time and the accepted clock window.
    pub fn parse(
        signature: Option<&str>, timestamp: Option<&str>, now: i64, tolerance: Duration,
    ) -> Result<Self, SignatureError> {
        let (Some(signature), Some(timestamp)) = (signature, timestamp) else {
            return Err(SignatureError::Missing);
        };
        let timestamp: i64 = timestamp
            .trim()
            .parse()
            .map_err(|_| SignatureError::Malformed)?;
        let age = now.saturating_sub(timestamp);
        if age.unsigned_abs() > tolerance.as_secs() {
            return Err(SignatureError::Stale { age_secs: age });
        }
        let hex = signature
            .trim()
            .strip_prefix(SCHEME)
            .ok_or(SignatureError::Malformed)?;
        let mac = hex_decode(hex).ok_or(SignatureError::Malformed)?;
        Ok(Self { timestamp, mac })
    }
}

/// Decode a hex string (either case) to bytes, or `None` if malformed.
fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    fn nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    s.as_bytes()
        .chunks(2)
        .map(|pair| Some((nibble(pair[0])? << 4) | nibble(pair[1])?))
        .collect()
}
