//! The keys a server verifies API tokens with, the ones tokens are signed
//! with, and the revocation list.

mod db_revocations;
mod key_choice;
mod keypair;
mod local_key;
mod public_key;
mod revocation_file;
mod secret_key;
#[cfg(test)]
mod tests;

pub(crate) use db_revocations::DbRevocations;
pub(crate) use key_choice::{KeyChoice, resolve_public_key};
pub(crate) use keypair::{generate_keypair, keypair_file};
pub(crate) use local_key::local_key_path;
pub(crate) use public_key::{parse_public, public_of, same_key};
pub(crate) use revocation_file::{
    append_revocation, lock_revocations, revocation_file, unrevoke_in_file,
};
#[cfg(test)]
pub(crate) use secret_key::parse_secret;
pub(crate) use secret_key::{load_secret, minting_key_matches};
