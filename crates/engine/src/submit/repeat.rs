use apollo_domain::task::TaskKind;

use super::Submit;
use crate::error::EngineError;

impl Submit {
    /// The task `owner` stored with `request_id`, when the request of `kind`
    /// with the hash `request_hash` made it. Else, the first that holds:
    ///
    /// - It was deleted: refused whatever the request is, until retention
    ///   forgets it, so deleted content never runs again.
    /// - It is of another kind, or made from another request:
    ///   [`EngineError::RequestConflict`].
    /// - It was made under another subject secret than this instance's, so the
    ///   hashes can't be compared: refused, for good only when the database
    ///   accepts this instance's.
    ///
    /// `None` when there is no such task, or no `request_id`. A judge request
    /// is refused then unless the database accepts this instance's secret,
    /// which is read anew.
    pub(super) async fn repeat_of(
        &self, kind: TaskKind, owner: Option<&str>, request_id: Option<&str>, request_hash: &str,
    ) -> Result<Option<String>, EngineError> {
        let secret = match kind {
            TaskKind::Classify => None,
            TaskKind::Judge => self.secret.as_ref(),
        };
        let mut secret_problem = None;
        if let Some((_, watch)) = secret {
            watch.refresh().await?;
            secret_problem = watch.problem();
        }

        let found = match request_id {
            Some(request_id) => self
                .store
                .task_by_request(owner, request_id)
                .await?
                .map(|found| (request_id, found)),
            None => None,
        };
        let Some((request_id, found)) = found else {
            return match secret_problem {
                Some(problem) => Err(EngineError::JudgeUnavailable(problem)),
                None => Ok(None),
            };
        };
        if found.deleted {
            return Err(EngineError::Precondition(format!(
                "task `{}` was deleted; use a new request_id",
                found.task_id
            )));
        }
        let conflict = EngineError::RequestConflict {
            request_id: request_id.to_string(),
            kind: found.kind,
        };
        if found.kind != kind {
            return Err(conflict);
        }
        if let Some((secret, _)) = secret
            && found.secret_id.as_ref() != Some(secret.id())
        {
            return Err(match secret_problem {
                Some(problem) => EngineError::JudgeUnavailable(problem),
                None => EngineError::Precondition(
                    "the server's subject secret changed; use a new request_id".into(),
                ),
            });
        }
        if found.request_hash.as_deref() != Some(request_hash) {
            return Err(conflict);
        }
        Ok(Some(found.task_id))
    }
}
