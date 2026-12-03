use anyhow::{Result, anyhow};
use pasetors::keys::{AsymmetricKeyPair, Generate};
use pasetors::paserk::FormatAsPaserk;
use pasetors::version4::V4;

pub(crate) fn generate_keypair() -> Result<(String, String)> {
    let kp = AsymmetricKeyPair::<V4>::generate().map_err(|e| anyhow!("generating keypair: {e}"))?;
    Ok((paserk(&kp.public)?, paserk(&kp.secret)?))
}

/// The keypair as `apollo keygen` prints it (also the local key file format).
pub(crate) fn keypair_file(public: &str, secret: &str) -> String {
    format!(
        "# PASETO v4 signing keypair\n\
         # Put the PUBLIC key in apollo's config under [auth].public_key.\n\
         # Keep the SECRET key safe — it mints API tokens via `apollo token`.\n\
         \n\
         public_key = \"{public}\"\n\
         secret_key = \"{secret}\"\n"
    )
}

pub(super) fn paserk(key: &impl FormatAsPaserk) -> Result<String> {
    let mut out = String::new();
    key.fmt(&mut out)
        .map_err(|e| anyhow!("encoding key as PASERK: {e}"))?;
    Ok(out)
}
