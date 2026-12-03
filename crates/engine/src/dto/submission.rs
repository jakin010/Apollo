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

#[cfg(test)]
impl Submission {
    /// A submission that fails its fetch at once (local files are refused), so
    /// its task finishes without a model or the network.
    pub(crate) fn local_file() -> Self {
        Self {
            input: Input::Image(apollo_domain::Url {
                main: "file:///nonexistent/apollo-test.png".into(),
                fallback: None,
            }),
            run: Run::Models(vec!["nsfw".into()]),
            metadata: Default::default(),
            request_id: None,
            content_hash: None,
        }
    }

    /// An image download from `url`, run through `nsfw`.
    pub(crate) fn image_at(url: &str) -> Self {
        Self {
            input: Input::Image(apollo_domain::Url {
                main: url.into(),
                fallback: None,
            }),
            ..Self::local_file()
        }
    }

    /// The staged upload at `path`, as an image.
    pub(crate) fn uploaded(path: &std::path::Path) -> Self {
        Self {
            input: Input::Bytes {
                path: path.to_path_buf(),
                kind: apollo_domain::MediaKind::Image,
            },
            ..Self::local_file()
        }
    }
}
