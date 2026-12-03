use std::time::Duration;

use pasetors::claims::Claims;
use pasetors::keys::AsymmetricSecretKey;
use pasetors::version4::V4;
use tonic::metadata::AsciiMetadataValue;

use crate::error::ClientError;

/// The `authorization` value for `token`, kept out of `Debug` and of HTTP/2
/// header compression.
fn bearer(token: &str) -> Result<AsciiMetadataValue, ClientError> {
    let mut value: AsciiMetadataValue = format!("Bearer {token}")
        .parse()
        .map_err(|_| ClientError::Auth("the token is not valid metadata".into()))?;
    value.set_sensitive(true);
    Ok(value)
}

/// How requests are authenticated.
pub(super) enum Auth {
    /// A pre-minted token (e.g. from `apollo token`), sent as-is.
    Token(AsciiMetadataValue),
    /// A secret key + claim settings used to sign a fresh PASETO v4 token for
    /// each request.
    Mint {
        secret: AsymmetricSecretKey<V4>,
        subject: String,
        ttl: Option<Duration>,
    },
}

impl Auth {
    /// Send a pre-minted `token`.
    pub(super) fn from_token(token: &str) -> Result<Self, ClientError> {
        bearer(token).map(Self::Token)
    }

    /// The `authorization` value for the next request.
    pub(super) fn header(&self) -> Result<AsciiMetadataValue, ClientError> {
        let (secret, subject, ttl) = match self {
            Auth::Token(token) => return Ok(token.clone()),
            Auth::Mint {
                secret,
                subject,
                ttl,
            } => (secret, subject, ttl),
        };
        let mut claims =
            Claims::new().map_err(|e| ClientError::Auth(format!("building claims: {e}")))?;
        claims
            .subject(subject)
            .map_err(|e| ClientError::Auth(format!("setting subject: {e}")))?;
        match ttl {
            Some(d) => claims
                .set_expires_in(d)
                .map_err(|e| ClientError::Auth(format!("setting expiry: {e}")))?,
            None => claims.non_expiring(),
        }
        let token = pasetors::public::sign(secret, &claims, None, None)
            .map_err(|e| ClientError::Auth(format!("signing token: {e}")))?;
        bearer(&token)
    }
}
