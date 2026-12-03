use super::fetched::Fetched;

/// The result of fetching an item's input once.
pub(super) struct FetchedInput {
    pub(super) fetched: Fetched,
    /// BLAKE3 of the content (lowercase hex), when it could be hashed.
    pub(super) content_hash: Option<String>,
    /// Whether the content came from the `fallback` URL rather than `main`.
    pub(super) used_fallback: bool,
}
