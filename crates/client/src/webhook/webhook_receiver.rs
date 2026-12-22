use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use tonic::transport::Server;
use tonic::transport::server::{Router, TcpIncoming};

use apollo_proto::WebhookSecret;
use apollo_proto::webhook_server::WebhookServer;
use apollo_proto::webhook_signature::DEFAULT_TOLERANCE;

use super::signature::Signature;
use super::verified::Verified;
use super::webhook_handler::{Handler, WebhookHandler};

/// Largest delivery accepted. Events carry the summary view (no per-sample
/// results), but a task with many models and long scans still adds up; tonic's
/// 4 MiB default is too tight to rely on.
pub(super) const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// A webhook receiver. Build it from a [`WebhookHandler`], optionally set a shared
/// `secret` so deliveries are signature-verified for you, then `serve`.
///
/// ```no_run
/// # async fn ex() -> Result<(), Box<dyn std::error::Error>> {
/// # use apollo_client::{WebhookReceiver, WebhookHandler, WebhookSecret, TaskEvent, Ack};
/// # use tonic::{Response, Status};
/// # struct Sink;
/// # #[tonic::async_trait] impl WebhookHandler for Sink {
/// #     async fn on_event(&self, _e: TaskEvent) -> Result<Response<Ack>, Status> { Ok(Response::new(Ack {})) }
/// # }
/// WebhookReceiver::new(Sink)
///     .secret(WebhookSecret::new("shared-secret")?) // must match the server's [webhook].secret
///     .serve("0.0.0.0:9090".parse()?)
///     .await?;
/// # Ok(()) }
/// ```
pub struct WebhookReceiver<H> {
    handler: H,
    secret: Option<WebhookSecret>,
    tolerance: Duration,
}

impl<H: WebhookHandler> WebhookReceiver<H> {
    /// A receiver that does not verify signatures.
    pub fn new(handler: H) -> Self {
        Self {
            handler,
            secret: None,
            tolerance: DEFAULT_TOLERANCE,
        }
    }

    /// Verify each delivery's signature using this shared secret (the same value
    /// as the apollo server's `[webhook].secret`). Deliveries with a missing,
    /// invalid, or stale signature are rejected with `unauthenticated` before the
    /// handler runs.
    #[must_use]
    pub fn secret(mut self, secret: WebhookSecret) -> Self {
        self.secret = Some(secret);
        self
    }

    /// How far a delivery's signed timestamp may be from this machine's clock
    /// (default 5 minutes). Older deliveries are treated as replays.
    #[must_use]
    pub fn signature_tolerance(mut self, tolerance: Duration) -> Self {
        self.tolerance = tolerance;
        self
    }

    fn router(self) -> Router {
        let server = WebhookServer::new(Handler::new(self.handler))
            .max_decoding_message_size(MAX_MESSAGE_BYTES);
        let router = match self.secret {
            Some(secret) => Server::builder().add_service(Verified {
                inner: server,
                signature: Signature {
                    secret,
                    tolerance: self.tolerance,
                },
            }),
            None => Server::builder().add_service(server),
        };
        #[cfg(feature = "reflection")]
        let router = router.add_service(Self::reflection());
        router
    }

    /// Build the v1 server-reflection service for a webhook receiver. Present only
    /// with the `reflection` feature; advertises the `Webhook` service (and the
    /// shared messages) — not `Tasks`, `Catalog` or `Blocklist`.
    #[cfg(feature = "reflection")]
    fn reflection() -> tonic_reflection::server::v1::ServerReflectionServer<
        impl tonic_reflection::server::v1::ServerReflection,
    > {
        tonic_reflection::server::Builder::configure()
            .register_encoded_file_descriptor_set(apollo_proto::WEBHOOK_DESCRIPTOR_SET)
            .build_v1()
            .expect("apollo Webhook reflection descriptor must be valid")
    }

    /// Serve the webhook receiver on `addr` until the process exits.
    pub async fn serve(self, addr: SocketAddr) -> Result<(), tonic::transport::Error> {
        self.router().serve(addr).await
    }

    /// Like [`serve_with_shutdown`](Self::serve_with_shutdown), on a listener
    /// already bound, so its port can't be taken in between.
    pub async fn serve_on<F>(
        self, listener: TcpIncoming, shutdown: F,
    ) -> Result<(), tonic::transport::Error>
    where
        F: Future<Output = ()>,
    {
        self.router()
            .serve_with_incoming_shutdown(listener, shutdown)
            .await
    }

    /// Like [`serve`](Self::serve), but stops gracefully when `shutdown` resolves.
    pub async fn serve_with_shutdown<F>(
        self, addr: SocketAddr, shutdown: F,
    ) -> Result<(), tonic::transport::Error>
    where
        F: Future<Output = ()>,
    {
        self.router().serve_with_shutdown(addr, shutdown).await
    }
}

/// Serve the webhook receiver on `addr` until the process exits. Convenience for
/// `WebhookReceiver::new(handler).serve(addr)` with no signature verification.
pub async fn serve_webhook<H: WebhookHandler>(
    addr: SocketAddr, handler: H,
) -> Result<(), tonic::transport::Error> {
    WebhookReceiver::new(handler).serve(addr).await
}

/// Like [`serve_webhook`], but stops gracefully when `shutdown` resolves.
pub async fn serve_webhook_with_shutdown<H, F>(
    addr: SocketAddr, handler: H, shutdown: F,
) -> Result<(), tonic::transport::Error>
where
    H: WebhookHandler,
    F: Future<Output = ()>,
{
    WebhookReceiver::new(handler)
        .serve_with_shutdown(addr, shutdown)
        .await
}
