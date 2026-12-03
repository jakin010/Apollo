use std::convert::Infallible;
use std::task::{Context, Poll};

use http_body_util::{BodyExt, Full, Limited};
use tonic::Status;
use tonic::body::Body;
use tonic::codegen::{BoxFuture, Service, http};
use tonic::server::NamedService;

use super::signature::Signature;
use super::webhook_receiver::MAX_MESSAGE_BYTES;

/// Wraps the `Webhook` service and verifies each request's signature against the
/// raw message bytes (as signed by the server) before passing it on. Verifying
/// the bytes as received — rather than a re-encoding of the decoded message —
/// keeps verification exact even if this receiver's schema is older or newer
/// than the server's.
#[derive(Clone)]
pub(super) struct Verified<S> {
    pub(super) inner: S,
    pub(super) signature: Signature,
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
        let signature = self.signature.clone();
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let headers = match signature.headers(&parts.headers) {
                Ok(headers) => headers,
                Err(status) => return Ok(status.into_http()),
            };
            let bytes = match Limited::new(body, MAX_MESSAGE_BYTES + 5).collect().await {
                Ok(collected) => collected.to_bytes(),
                Err(_) => {
                    return Ok(Status::resource_exhausted(
                        "webhook request is unreadable or too large",
                    )
                    .into_http());
                }
            };
            if let Err(status) = signature.check(&headers, &bytes) {
                return Ok(status.into_http());
            }
            let request = http::Request::from_parts(parts, Body::new(Full::new(bytes)));
            inner.call(request).await
        })
    }
}
