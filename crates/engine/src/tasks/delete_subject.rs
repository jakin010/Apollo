use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use apollo_domain::privacy::{KeyedHash, SubjectSecret};
use apollo_domain::subject::JudgeName;
use apollo_storage::StorageError;
use apollo_storage::dto::OwnerScope;

use super::Tasks;
use crate::dto::DeletedSubject;
use crate::error::EngineError;
use crate::judge::SecretWatch;
use crate::live::Live;
use crate::submit::SubjectKey;

/// Which judge tasks a delete of a subject takes, and what goes with them.
struct Doomed {
    subject: KeyedHash,
    /// `None` for every judge.
    judge: Option<JudgeName>,
    scope: OwnerScope,
    keep_sources: bool,
}

impl Tasks {
    /// Deletes every judge task about `subject_key` in `scope`, of `judge` or
    /// of every judge, configured or not, and unless `keep_sources` the
    /// sources of those tasks that are in `scope`, also when another judge
    /// used them. Their runs here stop at once, those elsewhere at their next
    /// renewal, and nothing they still write lands.
    ///
    /// A task or source that can't be deleted now is left for a later call
    /// ([`DeletedSubject::more`]). A call that fails, or whose caller stopped
    /// waiting, can be repeated too: a source is deleted before the judge task
    /// that names it, so a repeat still finds it.
    pub(crate) async fn delete_subject(
        &self, live: &Live, subject_key: &SubjectKey, judge: Option<JudgeName>, keep_sources: bool,
        scope: &OwnerScope,
    ) -> Result<DeletedSubject, EngineError> {
        let Some((secret, watch)) = self.secret.clone() else {
            return Err(EngineError::Precondition(
                "this server has no subject secret ([privacy].subject_key_secret_file)".into(),
            ));
        };
        let doomed = Doomed {
            subject: secret.subject_key_hash(subject_key.as_str()),
            judge,
            scope: scope.clone(),
            keep_sources,
        };
        let tasks = self.clone();
        Self::spawned(&live.config, async move {
            tasks.delete_subject_now(&secret, &watch, &doomed).await
        })
        .await
    }

    async fn delete_subject_now(
        &self, secret: &SubjectSecret, watch: &Arc<SecretWatch>, doomed: &Doomed,
    ) -> Result<DeletedSubject, EngineError> {
        watch.refresh().await?;
        if let Some(problem) = watch.problem() {
            return Err(EngineError::JudgeUnavailable(problem));
        }
        let store = &self.store;
        let mut deleted = DeletedSubject {
            earlier_secret_tasks: store
                .tasks_under_other_secrets(secret.id(), &doomed.scope)
                .await?,
            ..DeletedSubject::default()
        };
        let mut tried = BTreeSet::new();
        // Whether each source that was tried is gone.
        let mut sources = BTreeMap::new();
        // Until a look finds nothing new: a judge task may be accepted
        // meanwhile.
        loop {
            let mut found = self.fence(doomed).await?;
            // Each task is tried once a call.
            let before = found.len();
            found.retain(|id| !tried.contains(id));
            deleted.more |= found.len() < before;
            if found.is_empty() {
                break;
            }
            for id in found {
                let gone = self
                    .delete_judged(&id, doomed, &mut sources, &mut deleted)
                    .await;
                if let Err(e) = gone {
                    tracing::warn!(task = %id, error = %e, "could not delete a subject's judge task");
                    deleted.more = true;
                }
                tried.insert(id);
            }
        }
        tracing::info!(
            tasks = deleted.task_ids.len(),
            sources = deleted.source_ids.len(),
            more = deleted.more,
            earlier_secret_tasks = deleted.earlier_secret_tasks,
            "subject delete finished"
        );
        Ok(deleted)
    }

    /// Makes every doomed task a tombstone without a claim and stops its run
    /// here. Returns those, and the tombstones an earlier call left data of.
    async fn fence(&self, doomed: &Doomed) -> Result<BTreeSet<String>, StorageError> {
        let Doomed {
            subject,
            judge,
            scope,
            keep_sources: _,
        } = doomed;
        let judge = judge.as_ref();
        // Listed before the fence, so every task returned is a tombstone; one
        // accepted between the two is in the fence's answer.
        let mut found: BTreeSet<String> = self
            .store
            .subject_tasks(subject, judge, scope)
            .await?
            .into_iter()
            .collect();
        match self.store.fence_subject(subject, judge, scope).await {
            Ok(fenced) => found.extend(fenced),
            Err(e) => {
                // Some may be tombstones already.
                for id in &found {
                    if self.is_deleted(id).await {
                        self.stop_run(id);
                    }
                }
                return Err(e);
            }
        }
        for id in &found {
            self.stop_run(id);
        }
        Ok(found)
    }

    /// Deletes the fenced judge task `id` and, unless they are kept, its
    /// sources, adding to `deleted` what went. When a source is left, the task
    /// is too: only its refs name the source.
    async fn delete_judged(
        &self, id: &str, doomed: &Doomed, sources: &mut BTreeMap<String, bool>,
        deleted: &mut DeletedSubject,
    ) -> Result<(), StorageError> {
        if !doomed.keep_sources {
            let named = self.store.source_ids(id, &doomed.scope).await?;
            let mut all_gone = true;
            for source in named {
                let gone = match sources.get(&source) {
                    Some(gone) => *gone,
                    None => {
                        let gone = self.delete_source(&source, deleted).await;
                        sources.insert(source, gone);
                        gone
                    }
                };
                all_gone &= gone;
            }
            if !all_gone {
                deleted.more = true;
                return Ok(());
            }
        }
        let task = self.remove(id).await?;
        if task.is_some_and(|task| task.deleted_now) {
            deleted.task_ids.push(id.to_string());
        }
        Ok(())
    }

    /// Deletes the source `id`, adding it to `deleted`. Whether it is gone.
    async fn delete_source(&self, id: &str, deleted: &mut DeletedSubject) -> bool {
        match self.remove(id).await {
            Ok(task) => {
                if task.is_some_and(|task| task.deleted_now) {
                    deleted.source_ids.push(id.to_string());
                }
                true
            }
            Err(e) => {
                tracing::warn!(task = %id, error = %e, "could not delete a subject's source");
                false
            }
        }
    }
}
