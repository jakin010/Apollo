use anyhow::Result;
use clap::Args;

use crate::auth::Keypair;

#[derive(Args)]
pub(in crate::cli) struct KeygenArgs {}

impl KeygenArgs {
    /// Generate a PASETO v4 signing keypair and print both keys as PASERK.
    pub(in crate::cli) fn run(self) -> Result<()> {
        print!("{}", Keypair::generate()?.file_text()?);
        Ok(())
    }
}
