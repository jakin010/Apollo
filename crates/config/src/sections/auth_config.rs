use serde::{Deserialize, Serialize};

use crate::config::defaults;

/// Authentication — **on by default**. Every `Tasks`, `Catalog` and
/// `Blocklist` RPC must carry a valid PASETO v4 token signed by the matching
/// secret key (mint tokens with `apollo token`). Health and reflection stay
/// open.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    /// Require a token on every `Tasks`, `Catalog` and `Blocklist` RPC.
    /// Defaults to `true`; set `false` only on a trusted network (anyone who
    /// can reach the port can then submit work).
    #[serde(default = "crate::config::defaults::auth_enabled")]
    pub enabled: bool,
    /// PASERK-encoded v4 **public** key (`k4.public.…`) used to verify tokens.
    /// When unset, the server uses — creating on first start — a keypair kept in
    /// an owner-only `auth.key` file in its state directory, which `apollo token`
    /// also reads. On a SurrealDB that instances share, it is also stored there
    /// if no key is, and a different stored key refuses the start.
    #[serde(default)]
    pub public_key: Option<String>,
    /// The subjects each scope grants, applied on reload.
    #[serde(default)]
    pub scopes: AuthScopes,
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
            scopes: AuthScopes::default(),
            revocation_file: None,
        }
    }
}

/// `[auth.scopes]`: token subjects (`sub`) per scope. A subject in none of
/// them only sees the tasks it created.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthScopes {
    /// May read, cancel and delete every task.
    #[serde(default)]
    pub admin: Vec<String>,
    /// May use the `Blocklist` service: create the database lists `pdq`
    /// models match against, add and remove their hashes, and read them.
    /// Nobody else may, admins included, and nobody may with authentication
    /// disabled.
    #[serde(default)]
    pub blocklist: Vec<String>,
    /// May submit Classify with the calibration run profile.
    #[serde(default)]
    pub calibrator: Vec<String>,
}

impl AuthScopes {
    /// Each scope's name in `[auth.scopes]` with its subjects.
    pub fn named(&self) -> [(&'static str, &[String]); 3] {
        [
            ("admin", &self.admin),
            ("blocklist", &self.blocklist),
            ("calibrator", &self.calibrator),
        ]
    }
}
