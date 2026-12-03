use serde::{Deserialize, Serialize};

/// `[tls]` — serve the gRPC API over TLS. Omit the section to serve plaintext
/// (e.g. behind a TLS-terminating proxy). Relative paths resolve from the config
/// file's directory. Certificates are read at startup; restart to pick up a
/// renewed certificate.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    /// PEM certificate chain (leaf first) presented to clients.
    pub cert_file: String,
    /// PEM private key for `cert_file`.
    pub key_file: String,
    /// PEM CA bundle. When set, clients must present a certificate signed by it
    /// (mutual TLS), in addition to any `[auth]` token.
    #[serde(default)]
    pub client_ca_file: Option<String>,
}
