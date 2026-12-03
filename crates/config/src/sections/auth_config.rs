use serde::{Deserialize, Serialize};

use crate::config::defaults;

/// Authentication for the `Inference` service — **on by default**. Every
/// Inference RPC must carry a valid PASETO v4 token signed by the matching secret
/// key (mint tokens with `apollo token`). Health and reflection stay open.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    /// Require a token on every Inference RPC. Defaults to `true`; set `false`
    /// only on a trusted network (anyone who can reach the port can then submit
    /// work).
    #[serde(default = "crate::config::defaults::auth_enabled")]
    pub enabled: bool,
    /// PASERK-encoded v4 **public** key (`k4.public.…`) used to verify tokens.
    /// When unset, the server uses — creating on first start — a keypair kept in
    /// an owner-only `auth.key` file in its state directory, which `apollo token`
    /// also reads. On a SurrealDB that instances share, it is also stored there
    /// if no key is, and a different stored key refuses the start.
    #[serde(default)]
    pub public_key: Option<String>,
    /// Token subjects (`sub`) that may read, cancel and delete every task. Everyone else
    /// only sees the tasks their own subject created.
    #[serde(default)]
    pub admin_subjects: Vec<String>,
    /// Token subjects (`sub`) that may use the `Blocklist` service: create
    /// the database lists `pdq` models match against, add and remove their
    /// hashes, and read them. Nobody else may, admins included, and nobody
    /// may with authentication disabled.
    #[serde(default)]
    pub blocklist_subjects: Vec<String>,
    /// File listing revoked token ids and subjects (written by `apollo revoke`,
    /// re-read by running servers within seconds). Defaults to
    /// `revoked_tokens` in the server's state directory. Relative paths resolve
    /// from the config file's directory. On a database instances share, `apollo
    /// revoke` also stores the revocation there, and servers apply both lists.
    #[serde(default)]
    pub revocation_file: Option<String>,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            enabled: defaults::auth_enabled(),
            public_key: None,
            admin_subjects: Vec::new(),
            blocklist_subjects: Vec::new(),
            revocation_file: None,
        }
    }
}
