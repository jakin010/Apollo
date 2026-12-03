use tonic::transport::{Certificate, Identity, ServerTlsConfig};

/// Make `aws-lc-rs` the process-wide rustls crypto provider (unless one is
/// already set). rustls only picks a default automatically when exactly one
/// backend is compiled in; this binary links both `ring` and `aws-lc-rs`, and
/// both tonic's server TLS setup and the SurrealDB client's `wss://` connection
/// rely on the process default, so without this they panic. Every other TLS
/// client (media downloads, webhooks, model downloads) uses the default once one
/// is set, so this picks `aws-lc-rs`, which reqwest falls back to anyway and
/// which accepts everything `ring` does plus P-521 certificates. The binary calls
/// it first thing; [`serve`](crate::serve()) calls it again before serving TLS (a no-op once set).
pub fn install_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// PEM material for serving TLS.
#[derive(Clone)]
pub struct TlsSettings {
    /// Certificate chain presented to clients (leaf first).
    pub cert_pem: Vec<u8>,
    /// Private key for `cert_pem`.
    pub key_pem: Vec<u8>,
    /// When set, clients must present a certificate signed by this CA bundle
    /// (mutual TLS).
    pub client_ca_pem: Option<Vec<u8>>,
}

impl TlsSettings {
    pub(super) fn server_config(&self) -> ServerTlsConfig {
        let mut config =
            ServerTlsConfig::new().identity(Identity::from_pem(&self.cert_pem, &self.key_pem));
        if let Some(ca) = &self.client_ca_pem {
            config = config
                .client_ca_root(Certificate::from_pem(ca))
                .client_auth_optional(false);
        }
        config
    }
}
