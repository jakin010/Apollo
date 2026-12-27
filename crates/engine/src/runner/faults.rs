use apollo_domain::TaskError;

use crate::error::EngineError;

/// What a run does with the error a step is left with once its retries, or
/// those of its part's fetch, are spent. A cancel and a failing store aren't
/// sorted here: they end the step cancelled, and the run with the store's
/// error.
#[derive(Debug, Clone, Copy)]
pub(super) enum Faults {
    /// Every error fails its step, and is stored.
    Stored,
}

/// What [`Faults`] says of one error.
#[derive(Debug, PartialEq)]
pub(super) enum Fault {
    /// The step failed: its stored error.
    Stored(TaskError),
}

impl Faults {
    /// `error` kept the content the step reads from being fetched or decoded.
    pub(super) fn of_fetch(self, error: &EngineError) -> Fault {
        match self {
            Self::Stored => Fault::Stored(error.to_fetch_error()),
        }
    }

    /// `error` came from the step itself, once it had its content.
    pub(super) fn of_step(self, error: &EngineError) -> Fault {
        match self {
            Self::Stored => Fault::Stored(error.to_model_error()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use apollo_domain::ErrorKind;
    use apollo_media::MediaError;
    use apollo_storage::StorageError;

    use super::*;

    /// The kinds an error with a [`MachineFault`](crate::error::MachineFault)
    /// gets are held in `error.rs`.
    #[test]
    fn each_error_is_stored_with_its_text_and_the_kind_of_where_it_came_from() {
        use ErrorKind::{Decode, Fetch, Inference, Internal, ModelUnavailable, Timeout};
        // The error, its text, and its kind from a fetch and from a step.
        let rows: Vec<(EngineError, &str, ErrorKind, ErrorKind)> = vec![
            (
                MediaError::Http("status 503".into()).into(),
                "media error: http error: status 503",
                Fetch,
                Fetch,
            ),
            (
                MediaError::Decode("not an image".into()).into(),
                "media error: could not decode the input: not an image",
                Decode,
                Decode,
            ),
            (
                MediaError::Timeout {
                    program: "ffprobe",
                    after: Duration::from_secs(60),
                }
                .into(),
                "media error: ffprobe timed out after 60s",
                Timeout,
                Timeout,
            ),
            (
                EngineError::Incompatible("audio".into()),
                "incompatible input/model: audio",
                Decode,
                Internal,
            ),
            (
                EngineError::Timeout("model 'a' timed out".into()),
                "model 'a' timed out",
                Timeout,
                Timeout,
            ),
            (
                EngineError::inference("boom"),
                "inference error: boom",
                Internal,
                Inference,
            ),
            (
                EngineError::model_unavailable("gone"),
                "model unavailable: gone",
                Internal,
                ModelUnavailable,
            ),
            (
                EngineError::WorkerGone,
                "model worker unavailable",
                Internal,
                ModelUnavailable,
            ),
            (
                EngineError::UnknownModel("a".into()),
                "unknown or disabled model 'a'",
                Internal,
                Internal,
            ),
            (
                EngineError::Join("panicked".into()),
                "background task failed: panicked",
                Internal,
                Internal,
            ),
            (
                StorageError::Corrupt("a sample".into()).into(),
                "storage error: corrupt stored data: a sample",
                Internal,
                Internal,
            ),
        ];
        for (error, text, fetch, step) in rows {
            let stored = |kind| Fault::Stored(TaskError::new(kind, text));
            assert_eq!(Faults::Stored.of_fetch(&error), stored(fetch), "{text}");
            assert_eq!(Faults::Stored.of_step(&error), stored(step), "{text}");
        }
    }
}
