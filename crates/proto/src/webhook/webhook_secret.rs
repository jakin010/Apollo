use std::fmt;
use std::sync::Arc;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use super::webhook_signature::{SCHEME, SignatureError, SignedHeaders};

/// The secret a server and its webhook receiver share. Never empty: anyone
/// could sign with an empty one.
#[derive(Clone)]
pub struct WebhookSecret(Arc<[u8]>);

/// A webhook secret was empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the webhook secret is empty")]
pub struct EmptySecret;

impl WebhookSecret {
    pub fn new(secret: impl AsRef<[u8]>) -> Result<Self, EmptySecret> {
        match secret.as_ref() {
            [] => Err(EmptySecret),
            bytes => Ok(Self(bytes.into())),
        }
    }

    /// The `x-apollo-webhook-signature` value for `payload` sent at `timestamp`.
    pub fn sign(&self, timestamp: i64, payload: &[u8]) -> String {
        use fmt::Write;
        let bytes = self.mac(timestamp, payload).finalize().into_bytes();
        let mut out = String::with_capacity(SCHEME.len() + bytes.len() * 2);
        out.push_str(SCHEME);
        for b in bytes {
            let _ = write!(out, "{b:02x}");
        }
        out
    }

    /// Verify a delivery's raw message bytes against its headers. The
    /// comparison is constant-time.
    pub fn verify(&self, headers: &SignedHeaders, payload: &[u8]) -> Result<(), SignatureError> {
        self.mac(headers.timestamp, payload)
            .verify_slice(&headers.mac)
            .map_err(|_| SignatureError::Mismatch)
    }

    fn mac(&self, timestamp: i64, payload: &[u8]) -> Hmac<Sha256> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC accepts a key of any length");
        mac.update(timestamp.to_string().as_bytes());
        mac.update(b".");
        mac.update(payload);
        mac
    }
}

impl fmt::Debug for WebhookSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WebhookSecret(…)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webhook::webhook_signature::DEFAULT_TOLERANCE;

    const NOW: i64 = 1_800_000_000;

    fn secret(text: &str) -> WebhookSecret {
        WebhookSecret::new(text).unwrap()
    }

    fn sign(timestamp: i64, payload: &[u8]) -> String {
        secret("shared-secret").sign(timestamp, payload)
    }

    fn check(sig: &str, ts: &str, payload: &[u8]) -> Result<(), SignatureError> {
        let headers = SignedHeaders::parse(Some(sig), Some(ts), NOW, DEFAULT_TOLERANCE)?;
        secret("shared-secret").verify(&headers, payload)
    }

    #[test]
    fn a_signature_verifies_its_own_payload() {
        let sig = sign(NOW, b"payload");
        assert!(sig.starts_with("v1=") && sig.len() == 3 + 64);
        assert_eq!(check(&sig, &NOW.to_string(), b"payload"), Ok(()));
        // Upper-case hex is accepted too.
        let upper = format!("v1={}", sig[3..].to_uppercase());
        assert_eq!(check(&upper, &NOW.to_string(), b"payload"), Ok(()));
    }

    #[test]
    fn a_changed_payload_timestamp_or_secret_is_refused() {
        let sig = sign(NOW, b"payload");
        assert_eq!(
            check(&sig, &NOW.to_string(), b"payloaX"),
            Err(SignatureError::Mismatch)
        );
        // Moving the timestamp invalidates the signature even inside the window.
        assert_eq!(
            check(&sig, &(NOW - 1).to_string(), b"payload"),
            Err(SignatureError::Mismatch)
        );
        let headers =
            SignedHeaders::parse(Some(&sig), Some(&NOW.to_string()), NOW, DEFAULT_TOLERANCE)
                .unwrap();
        let other = secret("other-secret").verify(&headers, b"payload");
        assert_eq!(other, Err(SignatureError::Mismatch));
    }

    #[test]
    fn a_replay_outside_the_window_is_refused() {
        let old = NOW - 301;
        let sig = sign(old, b"p");
        assert_eq!(
            check(&sig, &old.to_string(), b"p"),
            Err(SignatureError::Stale { age_secs: 301 })
        );
        let future = NOW + 301;
        let sig = sign(future, b"p");
        assert!(matches!(
            check(&sig, &future.to_string(), b"p"),
            Err(SignatureError::Stale { .. })
        ));
        let edge = NOW - 300;
        assert_eq!(check(&sign(edge, b"p"), &edge.to_string(), b"p"), Ok(()));
    }

    #[test]
    fn missing_and_malformed_headers_are_refused() {
        let ts = NOW.to_string();
        assert_eq!(
            SignedHeaders::parse(None, Some(&ts), NOW, DEFAULT_TOLERANCE).map(drop),
            Err(SignatureError::Missing)
        );
        assert_eq!(
            SignedHeaders::parse(Some("v1=00"), None, NOW, DEFAULT_TOLERANCE).map(drop),
            Err(SignatureError::Missing)
        );
        let bare = sign(NOW, b"p")[3..].to_string(); // no "v1=" prefix
        assert_eq!(check(&bare, &ts, b"p"), Err(SignatureError::Malformed));
        assert_eq!(check("v1=zz", &ts, b"p"), Err(SignatureError::Malformed));
        assert_eq!(check("v1=00", "soon", b"p"), Err(SignatureError::Malformed));
    }

    #[test]
    fn an_empty_secret_is_refused() {
        assert_eq!(WebhookSecret::new("").unwrap_err(), EmptySecret);
    }

    #[test]
    fn debug_output_hides_the_secret() {
        assert!(!format!("{:?}", secret("hunter2")).contains("hunter2"));
    }
}
