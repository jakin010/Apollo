use std::convert::Infallible;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http_body_util::{BodyExt, Full, Limited};
use tonic::Status;
use tonic::body::Body;
use tonic::codegen::{BoxFuture, Service, http};
use tonic::server::NamedService;

use apollo_proto::webhook_signature::{self, SIGNATURE_HEADER, TIMESTAMP_HEADER};

use super::webhook_receiver::MAX_MESSAGE_BYTES;

/// Wraps the `Webhook` service and verifies each request's signature against the
/// raw message bytes (as signed by the server) before passing it on. Verifying
/// the bytes as received — rather than a re-encoding of the decoded message —
/// keeps verification exact even if this receiver's schema is older or newer
/// than the server's.
#[derive(Clone)]
pub(super) struct Verified<S> {
    pub(super) inner: S,
    pub(super) secret: Arc<[u8]>,
    pub(super) tolerance: Duration,
}

impl<S: NamedService> NamedService for Verified<S> {
    const NAME: &'static str = S::NAME;
}

impl<S> Service<http::Request<Body>> for Verified<S>
where
    S: Service<http::Request<Body>, Response = http::Response<Body>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
{
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<Self::Response, Self::Error>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: http::Request<Body>) -> Self::Future {
        // Use the instance that was driven to readiness; leave a fresh clone.
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        let secret = Arc::clone(&self.secret);
        let tolerance = self.tolerance;
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let bytes = match Limited::new(body, MAX_MESSAGE_BYTES + 5).collect().await {
                Ok(collected) => collected.to_bytes(),
                Err(_) => {
                    return Ok(Status::resource_exhausted(
                        "webhook request is unreadable or too large",
                    )
                    .into_http());
                }
            };
            if let Err(status) = check_signature(&parts.headers, &bytes, &secret, tolerance) {
                return Ok(status.into_http());
            }
            let request = http::Request::from_parts(parts, Body::new(Full::new(bytes)));
            inner.call(request).await
        })
    }
}

/// Verify the signature headers against the single gRPC message in `body`.
fn check_signature(
    headers: &http::HeaderMap, body: &[u8], secret: &[u8], tolerance: Duration,
) -> Result<(), Status> {
    let payload = grpc_message(body).ok_or_else(|| {
        Status::unauthenticated("cannot verify a compressed or malformed webhook request")
    })?;
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    webhook_signature::verify(
        secret,
        header(SIGNATURE_HEADER),
        header(TIMESTAMP_HEADER),
        payload,
        unix_now(),
        tolerance,
    )
    .map_err(|e| Status::unauthenticated(e.to_string()))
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
