use std::time::Duration;

use pasetors::claims::Claims;
use pasetors::keys::AsymmetricSecretKey;
use pasetors::version4::V4;

use crate::error::ClientError;

/// How requests are authenticated.
pub(super) enum Auth {
    /// A pre-minted token (e.g. from `apollo token`), sent as-is.
    Token(String),
    /// A secret key + claim settings used to sign a fresh PASETO v4 token for
    /// each request.
    Mint {
        secret: AsymmetricSecretKey<V4>,
        subject: String,
        ttl: Option<Duration>,
    },
}

impl Auth {
    /// The bearer token for the next request.
    pub(super) fn token(&self) -> Result<String, ClientError> {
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
        pasetors::public::sign(secret, &claims, None, None)
            .map_err(|e| ClientError::Auth(format!("signing token: {e}")))
    }
}
