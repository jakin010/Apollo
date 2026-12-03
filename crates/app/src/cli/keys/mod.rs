//! `apollo keygen` / `apollo token` — mint the PASETO v4 signing keypair and the
//! API tokens clients present to the server (authentication is on by default).
//!
//! `keygen` prints a fresh Ed25519 keypair as PASERK strings: put the public key
//! in `[auth].public_key` and keep the secret key safe. `token` signs a token
//! with that secret key; the printed string is the API key a client sends in the
//! `authorization` metadata.
//!
//! When `[auth].public_key` is not configured, the server instead uses a local
//! keypair stored in `<state dir>/auth.key` (owner-only, same format `keygen`
//! prints), created on first start. `token` reads that file when no other secret
//! key is given.
//!
//! Every minted token carries a random id (`jti`), printed to stderr. `revoke`
//! appends that id — or a whole subject — to the revocation file, which running
//! servers re-read within seconds; no keypair rotation needed.
//!
//! Instances sharing one database (SurrealDB) share one public key, stored
//! there: the first to start publishes its own (its secret key stays on that
//! host), and the others verify with it. `token` refuses to sign with a secret
//! key whose public key isn't the shared one, `revoke` also writes the
//! database, which every instance reads, and `publish-key` stores (or with
//! `--replace` rotates) the shared key.

mod keygen;
mod publish_key;
mod revoke;
#[cfg(test)]
mod tests;
mod token;

pub(super) use keygen::KeygenArgs;
pub(super) use publish_key::PublishKeyArgs;
pub(super) use revoke::RevokeArgs;
pub(super) use token::TokenArgs;
