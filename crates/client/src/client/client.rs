use std::sync::Arc;

use tonic::Request;
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};

use apollo_proto::blocklist_client::BlocklistClient;
use apollo_proto::inference_client::InferenceClient;

use super::auth::Auth;
use super::client_builder::ClientBuilder;
use crate::error::ClientError;

/// Parse `endpoint`, enabling TLS (system + webpki trust roots) for `https://`.
fn endpoint(endpoint: impl Into<String>) -> Result<Endpoint, ClientError> {
    endpoint_with_tls(endpoint, ClientTlsConfig::new())
}

/// Parse `endpoint`; for `https://`, apply `tls` on top of the system + webpki
/// trust roots.
pub(super) fn endpoint_with_tls(
    endpoint: impl Into<String>, tls: ClientTlsConfig,
) -> Result<Endpoint, ClientError> {
    let ep = Endpoint::from_shared(endpoint.into())?;
    if ep.uri().scheme_str() == Some("https") {
        return Ok(ep.tls_config(tls.with_enabled_roots())?);
    }
    Ok(ep)
}

/// A connection to an apollo server: its `Inference` service, and its
/// `Blocklist` service for the subjects allowed to use it.
///
/// Cheap to clone (clones share one HTTP/2 channel) and safe to share across
/// tasks — the call methods take `&self`. Use [`Client::builder`] for full
/// control (including authentication), or the `connect*` shortcuts for the
/// unauthenticated case.
#[derive(Clone)]
pub struct Client {
    pub(super) inner: InferenceClient<Channel>,
    pub(super) blocklist: BlocklistClient<Channel>,
    auth: Option<Arc<Auth>>,
}

impl Client {
    /// Start building a client for `endpoint`. Add a secret key to authenticate.
    pub fn builder(endpoint: impl Into<String>) -> ClientBuilder {
        ClientBuilder::new(endpoint)
    }

    /// Connect eagerly with no authentication; errors immediately if the server
    /// is unreachable. `https://` endpoints use TLS.
    pub async fn connect(endpoint: impl Into<String>) -> Result<Self, ClientError> {
        let channel = self::endpoint(endpoint)?.connect().await?;
        Ok(Self::with_channel(channel))
    }

    /// Build a client that connects on first use and reconnects automatically,
    /// with no authentication. `https://` endpoints use TLS.
    pub fn connect_lazy(endpoint: impl Into<String>) -> Result<Self, ClientError> {
        let channel = self::endpoint(endpoint)?.connect_lazy();
        Ok(Self::with_channel(channel))
    }

    /// Wrap a pre-built tonic [`Channel`] (custom TLS, interceptors, timeouts)
    /// with no automatic authentication.
    pub fn with_channel(channel: Channel) -> Self {
        Self::on(channel, None)
    }

    /// A client on `channel` for both services, authenticating with `auth`.
    pub(super) fn on(channel: Channel, auth: Option<Arc<Auth>>) -> Self {
        Self {
            inner: InferenceClient::new(channel.clone()),
            blocklist: BlocklistClient::new(channel),
            auth,
        }
    }

    /// Wrap `msg` in a request, attaching a freshly minted `authorization` bearer
    /// token when the client was built with a secret key.
    pub(super) fn request<T>(&self, msg: T) -> Result<Request<T>, ClientError> {
        let mut req = Request::new(msg);
        if let Some(auth) = &self.auth {
            let token = auth.token()?;
            let value = format!("Bearer {token}")
                .parse()
                .map_err(|_| ClientError::Auth("minted token is not valid metadata".into()))?;
            req.metadata_mut().insert("authorization", value);
        }
        Ok(req)
    }
}
