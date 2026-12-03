use anyhow::{Result, anyhow};
use pasetors::keys::{AsymmetricKeyPair, Generate};
use pasetors::version4::V4;

use super::{PublicKey, SecretKey};

/// A signing keypair. Not printable, as it holds the secret key.
pub(crate) struct Keypair {
    pub(crate) public: PublicKey,
    pub(crate) secret: SecretKey,
}

impl Keypair {
    pub(crate) fn generate() -> Result<Self> {
        let pair =
            AsymmetricKeyPair::<V4>::generate().map_err(|e| anyhow!("generating keypair: {e}"))?;
        Ok(Self {
            public: PublicKey::try_from(pair.public)?,
            secret: SecretKey::from(pair.secret),
        })
    }

    /// The keypair, secret key included, as `apollo keygen` prints it (also the
    /// local key file format).
    pub(crate) fn file_text(&self) -> Result<String> {
        Ok(format!(
            "# PASETO v4 signing keypair\n\
             # Put the PUBLIC key in apollo's config under [auth].public_key.\n\
             # Keep the SECRET key safe — it mints API tokens via `apollo token`.\n\
             \n\
             public_key = \"{}\"\n\
             secret_key = \"{}\"\n",
            self.public,
            self.secret.to_paserk()?
        ))
    }
}
