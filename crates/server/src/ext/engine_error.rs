use apollo_engine::{EngineError, StorageError};
use tonic::Status;
use tonic::metadata::MetadataValue;

use super::status::{OVERLOADED_HEADER, StatusExt};

pub(crate) trait EngineErrorExt {
    /// The gRPC status for an engine error. Submit-time validation failures are
    /// client errors, and a database that gave no answer is unavailable;
    /// everything else is internal.
    fn into_status(self) -> Status;
}

impl EngineErrorExt for EngineError {
    fn into_status(self) -> Status {
        match self {
            // Probably unreachable for now, so worth retrying. A Classify told so may
            // still have its task stored and run once the database answers: a retry
            // with the same `request_id` then gets that task instead of another.
            _ if self.is_storage_unanswered() => Status::unavailable(self.to_string()),
            EngineError::UnknownModel(_)
            | EngineError::Incompatible(_)
            | EngineError::Config(_)
            | EngineError::UnknownPlan(_)
            | EngineError::PlanDisabled(_)
            | EngineError::UploadMismatch(_) => Status::invalid_argument(self.to_string()),
            // A `request_id` whose task was made from another request: it
            // stays so, wherever it is sent.
            EngineError::RequestConflict { .. } => Status::failed_precondition(self.to_string()),
            EngineError::UnknownTask(_) | EngineError::UnknownSource(_) => {
                Status::not_found(self.to_string())
            }
            // An instance with another config may have it.
            EngineError::UnknownJudge(_) => Status::failed_precondition(self.to_string()),
            EngineError::JudgeUnavailable(_) => Status::unavailable(self.to_string()),
            // Blocklists: a list no model here matches against, one not created
            // yet, a write refused before anything was written, and one that kept
            // conflicting with other writers (nothing written; worth retrying).
            EngineError::UnknownList(_) => Status::failed_precondition(self.to_string()),
            EngineError::Storage(StorageError::NoSuchList(_)) => {
                Status::not_found(self.to_string())
            }
            EngineError::Storage(StorageError::Invalid(_)) => {
                Status::invalid_argument(self.to_string())
            }
            EngineError::Storage(StorageError::Contended(_)) => {
                Status::unavailable(self.to_string())
            }
            EngineError::Invalid(_) => Status::invalid_argument(self.to_string()),
            EngineError::Precondition(_) => Status::failed_precondition(self.to_string()),
            // Every instance would refuse it too.
            EngineError::ListFull(message) => Status::too_large(message),
            // A watch ended by the stop: another instance can take it up.
            EngineError::ShuttingDown => Status::unavailable("server stopping; watch again"),
            EngineError::Overloaded { reason, .. } => {
                // Nothing was stored, so the request may be sent to another
                // instance; the tag lets a proxy or client tell this apart from a
                // size limit, which every instance would refuse.
                let mut status = Status::resource_exhausted(self.to_string());
                status.metadata_mut().insert(
                    OVERLOADED_HEADER,
                    MetadataValue::from_static(reason.as_str()),
                );
                status
            }
            other => Status::failed(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use apollo_engine::Overload;
    use std::time::Duration;

    #[test]
    fn a_storage_timeout_is_unavailable_and_other_storage_errors_internal() {
        let timeout = EngineError::Storage(StorageError::Timeout(Duration::from_secs(30)));
        assert_eq!(timeout.into_status().code(), tonic::Code::Unavailable);
        let unanswered = EngineError::Storage(StorageError::Unanswered("reset".into()));
        assert_eq!(unanswered.into_status().code(), tonic::Code::Unavailable);
        let other = EngineError::Storage(StorageError::Surreal("boom".into()));
        assert_eq!(other.into_status().code(), tonic::Code::Internal);
    }

    #[test]
    fn an_unknown_source_or_judge_and_an_unavailable_judge_map_to_their_codes() {
        let source = EngineError::UnknownSource("parts[0] (`p1`): task not found".into());
        let judge = EngineError::JudgeUnavailable("blocklist `x` isn't loaded".into());
        let unknown = EngineError::UnknownJudge("profiles".parse().unwrap());
        for (error, code, message) in [
            (
                unknown,
                tonic::Code::FailedPrecondition,
                "judge `profiles` is not configured",
            ),
            (
                source,
                tonic::Code::NotFound,
                "parts[0] (`p1`): task not found",
            ),
            (
                judge,
                tonic::Code::Unavailable,
                "judge unavailable: blocklist `x` isn't loaded",
            ),
        ] {
            let status = error.into_status();
            assert_eq!((status.code(), status.message()), (code, message));
        }
    }

    #[test]
    fn blocklist_errors_map_to_their_codes() {
        use tonic::Code;
        for (error, code) in [
            (
                EngineError::UnknownList("l".into()),
                Code::FailedPrecondition,
            ),
            (
                EngineError::Storage(StorageError::NoSuchList("l".into())),
                Code::NotFound,
            ),
            (
                EngineError::Storage(StorageError::Invalid("adds[0]".into())),
                Code::InvalidArgument,
            ),
            (
                EngineError::Storage(StorageError::Contended("conflict".into())),
                Code::Unavailable,
            ),
            (
                EngineError::Invalid("category 9".into()),
                Code::InvalidArgument,
            ),
            (
                EngineError::Invalid("hashes[1]".into()),
                Code::InvalidArgument,
            ),
            (
                EngineError::Precondition("not completed".into()),
                Code::FailedPrecondition,
            ),
        ] {
            assert_eq!(error.into_status().code(), code);
        }
        // A full list: every instance would refuse it too.
        let full = EngineError::ListFull("over 2".into()).into_status();
        assert_eq!(
            (full.code(), full.message()),
            (Code::ResourceExhausted, "over 2")
        );
        assert_eq!(full.metadata().get("grpc-retry-pushback-ms").unwrap(), "-1");
        assert!(full.metadata().get(OVERLOADED_HEADER).is_none());
    }

    #[test]
    fn an_overloaded_refusal_is_resource_exhausted_and_names_its_limit() {
        for (reason, name) in [
            (Overload::Queue, "queue"),
            (Overload::Memory, "memory"),
            (Overload::Bulk, "bulk"),
            (Overload::Judge, "judge"),
        ] {
            let error = EngineError::Overloaded {
                reason,
                message: "limit 1".into(),
            };
            let status = error.into_status();
            assert_eq!(status.code(), tonic::Code::ResourceExhausted, "{name}");
            assert_eq!(status.metadata().get(OVERLOADED_HEADER).unwrap(), name);
        }
    }

    #[test]
    fn shutting_down_maps_to_unavailable() {
        let status = EngineError::ShuttingDown.into_status();
        assert_eq!(status.code(), tonic::Code::Unavailable);
        assert_eq!(status.message(), "server stopping; watch again");
    }
}
