use std::sync::Arc;
use std::time::Duration;

use tonic::transport::{Certificate, ClientTlsConfig, Endpoint, Identity};

use pasetors::keys::AsymmetricSecretKey;
use pasetors::version4::V4;

use super::auth::Auth;
use super::client::Client;
use crate::error::ClientError;
use crate::ext::EndpointExt;

/// Default lifetime of a minted auth token. A fresh token is signed per request,
/// so a short lifetime costs nothing and limits the damage of a leaked token.
const DEFAULT_TOKEN_TTL: Duration = Duration::from_secs(5 * 60);

/// Builder for [`Client`], including authentication. The server requires a
/// token by default; give the client either a token minted by `apollo token`
/// (preferred — the client never holds the signing key) or the secret key, in
/// which case a short-lived token is minted per request.
///
/// ```no_run
/// # async fn f() -> Result<(), apollo_client::ClientError> {
/// let client = apollo_client::Client::builder("https://apollo.internal:8080")
///     .token("v4.public.…") // from `apollo token --subject ingest-worker`
///     .build()
///     .await?;
/// # Ok(()) }
/// ```
pub struct ClientBuilder {
    endpoint: String,
    lazy: bool,
    token: Option<String>,
    secret_key: Option<String>,
    subject: String,
    ttl: Option<Duration>,
    ca_pem: Option<Vec<u8>>,
    identity: Option<(Vec<u8>, Vec<u8>)>,
    tls_domain: Option<String>,
}

impl ClientBuilder {
    pub(super) fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            lazy: false,
            token: None,
            secret_key: None,
            subject: "apollo-client".to_string(),
            ttl: Some(DEFAULT_TOKEN_TTL),
            ca_pem: None,
            identity: None,
            tls_domain: None,
        }
    }

    /// Also trust this PEM CA certificate for an `https://` endpoint (e.g. a
    /// private CA or a self-signed server certificate). The system and webpki
    /// roots stay trusted.
    #[must_use]
    pub fn ca_certificate(mut self, pem: impl Into<Vec<u8>>) -> Self {
        self.ca_pem = Some(pem.into());
        self
    }

    /// Present this PEM certificate + private key to the server (mutual TLS, for
    /// servers configured with `[tls].client_ca_file`).
    #[must_use]
    pub fn client_identity(
        mut self, cert_pem: impl Into<Vec<u8>>, key_pem: impl Into<Vec<u8>>,
    ) -> Self {
        self.identity = Some((cert_pem.into(), key_pem.into()));
        self
    }

    /// Verify the server certificate against this name instead of the
    /// endpoint's host (e.g. connecting by IP to a certificate issued for a
    /// hostname).
    #[must_use]
    pub fn tls_domain_name(mut self, name: impl Into<String>) -> Self {
        self.tls_domain = Some(name.into());
        self
    }

    /// Connect on first use (and reconnect automatically) instead of eagerly.
    #[must_use]
    pub fn lazy(mut self, lazy: bool) -> Self {
        self.lazy = lazy;
        self
    }

    /// Authenticate with a pre-minted token (from `apollo token`), sent on every
    /// request. Takes precedence over [`secret_key`](Self::secret_key).
    #[must_use]
    pub fn token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Authenticate by minting a PASETO token from this PASERK secret key
    /// (`k4.secret.…`) on every request. Prefer [`token`](Self::token) where
    /// possible: whoever holds the secret key can mint tokens for any subject.
    /// Without a token or key, requests are sent unauthenticated.
    #[must_use]
    pub fn secret_key(mut self, paserk: impl Into<String>) -> Self {
        self.secret_key = Some(paserk.into());
        self
    }

    /// Subject (`sub`) claim placed in minted tokens. Defaults to `apollo-client`.
    #[must_use]
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = subject.into();
        self
    }

    /// Expiry for minted tokens (default 5 minutes). A fresh token is signed per
    /// request, so short TTLs are cheap and safe.
    #[must_use]
    pub fn token_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = Some(ttl);
        self
    }

    /// Mint tokens without an expiry. Not recommended: a leaked non-expiring
    /// token stays valid until the server's keypair is rotated.
    #[must_use]
    pub fn non_expiring_tokens(mut self) -> Self {
        self.ttl = None;
        self
    }

    /// Resolve the endpoint (TLS for `https://`), set up authentication, and
    /// connect.
    pub async fn build(self) -> Result<Client, ClientError> {
        let custom_tls =
            self.ca_pem.is_some() || self.identity.is_some() || self.tls_domain.is_some();
        let https = Endpoint::from_shared(self.endpoint.clone())?
            .uri()
            .scheme_str()
            == Some("https");
        if custom_tls && !https {
            return Err(ClientError::Config(
                "TLS options (CA certificate, client identity, domain name) need an https:// endpoint"
                    .into(),
            ));
        }
        let auth = match (self.token, self.secret_key) {
            (Some(token), _) => Some(Arc::new(Auth::from_token(token.trim())?)),
            (None, Some(paserk)) => {
                let secret = AsymmetricSecretKey::<V4>::try_from(paserk.trim())
                    .map_err(|e| ClientError::Auth(format!("parsing secret key: {e}")))?;
                Some(Arc::new(Auth::Mint {
                    secret,
                    subject: self.subject,
                    ttl: self.ttl,
                }))
            }
            (None, None) => None,
        };
        let mut tls = ClientTlsConfig::new();
        if let Some(ca) = &self.ca_pem {
            tls = tls.ca_certificate(Certificate::from_pem(ca));
        }
        if let Some((cert, key)) = &self.identity {
            tls = tls.identity(Identity::from_pem(cert, key));
        }
        if let Some(domain) = self.tls_domain {
            tls = tls.domain_name(domain);
        }
        let endpoint = Endpoint::parse_with_tls(self.endpoint, tls)?;
        let channel = if self.lazy {
            endpoint.connect_lazy()
        } else {
            endpoint.connect().await?
        };
        Ok(Client::on(channel, auth))
    }
}
