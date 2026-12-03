use anyhow::anyhow;
use apollo_storage::SharedKey;

pub(crate) trait SharedKeyExt {
    /// The node that published it.
    fn node_name(&self) -> &str;

    /// The error for a stored key that doesn't parse.
    fn invalid_error(&self) -> anyhow::Error;
}

impl SharedKeyExt for SharedKey {
    fn node_name(&self) -> &str {
        self.node.as_deref().unwrap_or("(unknown)")
    }

    fn invalid_error(&self) -> anyhow::Error {
        anyhow!(
            "the database's shared public key is invalid ({}, published by node {}); replace it \
             with `apollo publish-key --replace`",
            self.public_key,
            self.node_name()
        )
    }
}
