use std::collections::BTreeMap;

use apollo_domain::Input;

use super::Run;

/// One input, what to run on it, and the client's task fields.
#[derive(Debug, Clone, PartialEq)]
pub struct Submission {
    pub input: Input,
    pub run: Run,
    /// Echoed back on the task and in webhooks.
    pub metadata: BTreeMap<String, String>,
    /// Idempotency key: the same owner submitting it again gets the existing
    /// task back. A repeat whose task was deleted is refused
    /// ([`EngineError::Precondition`](crate::EngineError::Precondition)) until
    /// retention removes the tombstone.
    pub request_id: Option<String>,
    /// BLAKE3 of an [`Input::Bytes`] upload (lowercase hex), when the caller
    /// already hashed it while staging. Stored on the item with the task, and
    /// the worker then does not hash the upload again. Ignored for other
    /// inputs, whose content is only known once fetched.
    pub content_hash: Option<String>,
}
