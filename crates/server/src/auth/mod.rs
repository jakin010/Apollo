//! PASETO v4 (public / asymmetric) authentication for the `Inference` and
//! `Blocklist` services.
//!
//! Tokens are minted out-of-band by the `apollo token` CLI, which signs a set of
//! claims with an Ed25519 **secret** key. The server holds only the matching
//! **public** key and verifies the token on every `Inference` and `Blocklist`
//! RPC via a tonic interceptor. Health and reflection are deliberately left
//! unauthenticated so load balancers and tooling can probe them.
//!
//! Clients present the token in the `authorization` metadata, with or without a
//! `Bearer ` prefix. A verified token must carry a subject (`sub`); the
//! interceptor attaches it to the request as a [`Caller`], which the services
//! use to scope tasks to the subject that created them, and to let only
//! `[auth].blocklist_subjects` use the `Blocklist` service.
//!
//! Individual tokens are revoked without rotating the keypair through a
//! revocation file (see [`Revocation`](apollo_domain::Revocation)): one entry
//! per line, either a token id (`jti`, printed by `apollo token`) or a whole
//! subject. On a database instances share, revocations are also stored there
//! ([`AuthSettings::shared_revocations`]), and a token is refused when either
//! list revokes it. Running servers re-read both every few seconds
//! ([`AuthInterceptor::watch_revocations`]).

mod caller;
mod interceptor;
mod revocations;
mod settings;
#[cfg(test)]
mod tests;
mod verifier;

pub use apollo_domain::Revocation;
pub use caller::Caller;
pub use interceptor::{AuthError, AuthInterceptor};
pub use revocations::RevocationSource;
pub use settings::AuthSettings;
