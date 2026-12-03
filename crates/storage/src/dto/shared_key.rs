/// The public key every instance sharing a database verifies tokens with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedKey {
    /// PASERK (`k4.public.…`).
    pub public_key: String,
    /// The node that stored it, if known.
    pub node: Option<String>,
}
