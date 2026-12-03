use anyhow::Context;
use apollo_config::TlsConfig;
use apollo_server::TlsSettings;

pub(crate) trait TlsConfigExt {
    /// The PEM files of `[tls]`, read.
    fn settings(&self) -> anyhow::Result<TlsSettings>;
}

impl TlsConfigExt for TlsConfig {
    fn settings(&self) -> anyhow::Result<TlsSettings> {
        let read = |what: &str, path: &str| {
            std::fs::read(path).with_context(|| format!("reading [tls].{what} {path}"))
        };
        Ok(TlsSettings {
            cert_pem: read("cert_file", &self.cert_file)?,
            key_pem: read("key_file", &self.key_file)?,
            client_ca_pem: self
                .client_ca_file
                .as_deref()
                .map(|p| read("client_ca_file", p))
                .transpose()?,
        })
    }
}
