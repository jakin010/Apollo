use tonic::transport::{ClientTlsConfig, Endpoint};

use crate::error::ClientError;

pub(crate) trait EndpointExt: Sized {
    /// Parse `endpoint`; for `https://`, apply `tls` on top of the system + webpki
    /// trust roots.
    fn parse_with_tls(
        endpoint: impl Into<String>, tls: ClientTlsConfig,
    ) -> Result<Self, ClientError>;
}

impl EndpointExt for Endpoint {
    fn parse_with_tls(
        endpoint: impl Into<String>, tls: ClientTlsConfig,
    ) -> Result<Self, ClientError> {
        let ep = Self::from_shared(endpoint.into())?;
        if ep.uri().scheme_str() == Some("https") {
            return Ok(ep.tls_config(tls.with_enabled_roots())?);
        }
        Ok(ep)
    }
}
