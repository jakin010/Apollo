use std::collections::HashMap;
use std::sync::Arc;

use apollo_config::Config;
use apollo_domain::model::ModelName;
use apollo_domain::subject::{PartContent, PartId, Subject};
use apollo_domain::task::{RunProfile, TaskKind};
use apollo_domain::{MediaKind, Modality, TaskState};
use apollo_policy::{OnMissing, Policy};
use apollo_storage::dto::{OwnerScope, SourceHead, TaskRef};

use super::Submit;
use super::source_results::SourceResults;
use super::unread_parts::UnreadParts;
use crate::blocklist::Blocklists;
use crate::error::EngineError;
use crate::live::Live;

/// A part whose source the caller and the policy may use.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CheckedSource {
    /// The part's index in the subject.
    part: u32,
    kind: MediaKind,
    head: SourceHead,
}

impl Submit {
    /// What a judge under `policy` stores of `subject`'s sources, in part
    /// order: a copy of each one's results, as they count now. Refuses the
    /// subject when a source can't be used, a blocklist it needs isn't loaded,
    /// it is too large with the copied text, or the policy's `on_missing`
    /// doesn't take what a source lacks.
    #[cfg_attr(not(test), expect(dead_code, reason = "submitting a judge calls it"))]
    pub(crate) async fn resolve(
        &self, live: &Live, policy: &Policy, subject: &Subject, scope: &OwnerScope,
        blocklists: &Blocklists,
    ) -> Result<Vec<TaskRef>, EngineError> {
        let config = &live.config;
        let sources = self.check_sources(config, policy, subject, scope).await?;
        if sources.is_empty() {
            return Ok(Vec::new());
        }
        let required = sources
            .iter()
            .flat_map(|source| policy.required(source.kind).unwrap_or_default())
            .map(|required| &required.model);
        let mut lists = blocklists.run_lists(config, required)?;

        let ids: Vec<String> = sources.iter().map(|s| s.head.id.clone()).collect();
        let models: Vec<ModelName> = policy.models().into_iter().cloned().collect();
        let mut steps = Submit::within(config, async {
            Ok(self.store.source_results(&ids, &models).await?)
        })
        .await?;
        let mut sources: Vec<(CheckedSource, SourceResults)> = sources
            .into_iter()
            .map(|source| {
                let steps = steps.remove(&source.head.id).unwrap_or_default();
                (source, SourceResults::new(steps))
            })
            .collect();

        // A stop counts by the matches of the step that fired, also when the
        // policy doesn't require that step's model of this kind of media.
        let gates = sources
            .iter()
            .flat_map(|(_, results)| results.gate_models())
            .filter(|model| models.contains(model) && !lists.contains_key(*model));
        lists.extend(blocklists.run_lists(config, gates)?);

        let in_force: HashMap<String, Arc<str>> = config
            .models
            .keys()
            .filter_map(|model| Some((model.clone(), live.workers.mr1(model)?)))
            .collect();
        for (model, list) in &lists {
            // Without a probe nothing reads the matches, and the policy didn't
            // ask for the hashes that matching again needs.
            if policy.probes_of(model).is_empty() {
                continue;
            }
            let mut results: Vec<_> = sources
                .iter_mut()
                .flat_map(|(_, results)| results.in_force_of(model, |m| in_force.get(m).cloned()))
                .collect();
            let stored = results.iter_mut().map(|r| std::mem::take(*r)).collect();
            for (result, matched) in results.into_iter().zip(list.rematch(stored).await?) {
                *result = matched;
            }
        }

        let pinned = policy.clone();
        let refs = tokio::task::spawn_blocking(move || {
            let in_force = |model: &str| in_force.get(model).cloned();
            let refs = sources.into_iter().map(|(source, results)| TaskRef {
                part: source.part,
                source_id: source.head.id,
                copy: Some(results.condense(source.kind, &pinned, in_force)),
            });
            refs.collect::<Vec<_>>()
        })
        .await
        .map_err(|e| EngineError::Join(e.to_string()))?;

        Self::check_size(config, subject, &refs)?;
        if policy.on_missing == OnMissing::Fail {
            let unread = UnreadParts::of_sources(subject, &refs);
            if !unread.is_empty() {
                return Err(EngineError::Precondition(unread.to_string()));
            }
        }
        Ok(refs)
    }

    /// Refuses a subject that is over `[limits].max_subject_bytes` with the
    /// text copied from its sources.
    fn check_size(config: &Config, subject: &Subject, refs: &[TaskRef]) -> Result<(), EngineError> {
        let copies = refs.iter().filter_map(|source| source.copy.as_ref());
        let copied: usize = copies
            .filter_map(|copy| copy.text.as_ref())
            .map(|copied| copied.text.len())
            .sum();
        let size = (subject.size() + copied) as u64;
        let max = config.limits.max_subject_bytes();
        if size > max {
            return Err(EngineError::Invalid(format!(
                "the subject is {size} bytes with the text copied from its sources, over the \
                 {max}-byte limit ([limits].max_subject_bytes)"
            )));
        }
        Ok(())
    }

    /// The sources of `subject`, in part order, once each is an ended Classify
    /// in `scope` of a kind of media `policy` names results for. Otherwise the
    /// problem of the first part that has one. One the caller can't reach is
    /// answered as one that doesn't exist, whatever else is wrong with it.
    async fn check_sources(
        &self, config: &Config, policy: &Policy, subject: &Subject, scope: &OwnerScope,
    ) -> Result<Vec<CheckedSource>, EngineError> {
        let sources: Vec<(u32, &PartId, &String)> = (0..)
            .zip(&subject.parts)
            .filter_map(|(index, part)| match &part.content {
                PartContent::Source(task_id) => Some((index, &part.id, task_id)),
                PartContent::Text(_) => None,
            })
            .collect();
        if sources.is_empty() {
            return Ok(Vec::new());
        }

        let ids: Vec<String> = sources.iter().map(|(.., id)| (*id).clone()).collect();
        let heads =
            Submit::within(config, async { Ok(self.store.source_heads(&ids).await?) }).await?;
        let heads: HashMap<&str, &SourceHead> =
            heads.iter().map(|head| (head.id.as_str(), head)).collect();
        sources
            .into_iter()
            .map(|(part, id, task_id)| {
                let head = heads.get(task_id.as_str()).copied();
                CheckedSource::new(part, id, head, policy, scope)
            })
            .collect()
    }
}

impl CheckedSource {
    /// The source of the part `id` at index `part`, whose task is stored as
    /// `head` (`None`: not stored). An error names the part, never the task.
    fn new(
        part: u32, id: &PartId, head: Option<&SourceHead>, policy: &Policy, scope: &OwnerScope,
    ) -> Result<Self, EngineError> {
        let at = |problem: &str| format!("parts[{part}] (`{id}`): {problem}");
        let reached = head.filter(|head| {
            head.state != TaskState::Deleted
                && match scope {
                    OwnerScope::All => true,
                    OwnerScope::Owner(owner) => head.owner.as_ref() == Some(owner),
                }
        });
        let Some(head) = reached else {
            return Err(EngineError::UnknownSource(at("task not found")));
        };
        if head.kind == TaskKind::Judge {
            return Err(EngineError::Invalid(at("a Judge task can't be a source")));
        }
        if head.profile == RunProfile::Calibration {
            return Err(EngineError::Invalid(at(
                "a task run with the calibration profile can't be a source",
            )));
        }
        if !head.state.is_terminal() {
            return Err(EngineError::Precondition(at("the task hasn't ended yet")));
        }
        // Only a tombstone has no input, and those are answered above.
        let Some(modality) = head.modality else {
            return Err(EngineError::UnknownSource(at("task not found")));
        };
        let kind = match modality {
            Modality::Text => {
                return Err(EngineError::Invalid(at(
                    "the task classified a text; send the text itself",
                )));
            }
            Modality::Image => MediaKind::Image,
            Modality::Video => MediaKind::Video,
            Modality::Audio => MediaKind::Audio,
        };
        if policy.required(kind).is_none() {
            return Err(EngineError::Invalid(at(&format!(
                "the policy names no results for a source of kind `{}`",
                modality.as_str()
            ))));
        }
        Ok(Self {
            part,
            kind,
            head: head.clone(),
        })
    }
}

#[cfg(test)]
mod tests {

    use apollo_domain::subject::{CopiedText, SourceCopy};
    use apollo_domain::task::Task;
    use apollo_domain::{Input, Url};
    use apollo_policy::testing::full_policy;
    use apollo_storage::store::Storage;
    use apollo_storage::testing::StorageTestExt;
    use apollo_storage::{Delivery, Fence, Finished, StorageError};

    use super::*;
    use crate::testing::store::Scratch;
    use crate::testing::{Stalled, Unrun, config_at, plant_judge, subject_of};

    fn config(toml: &str) -> Config {
        config_at(&tempfile::tempdir().unwrap(), toml)
    }

    fn alice() -> OwnerScope {
        OwnerScope::Owner("alice".into())
    }

    fn url() -> Url {
        Url {
            main: "https://example.com/s3cret".into(),
            fallback: None,
        }
    }

    fn image() -> Input {
        Input::Image(url())
    }

    /// A Classify over `input`, in `state`.
    async fn plant(
        store: &dyn Storage, id: &str, owner: Option<&str>, profile: RunProfile, input: Input,
        state: TaskState,
    ) {
        let owner = owner.map(str::to_string);
        let task = Task::new(id, TaskKind::Classify, "revision", profile, owner);
        store.create_plain(&task, input, None).await;
        match state {
            TaskState::Queued => {}
            TaskState::Processing => {
                let moved = store.set_task_state(id, state, Fence::Unchecked).await;
                assert!(moved.unwrap());
            }
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled => {
                let finished = store
                    .finish_plain(id, state, None, Fence::Unchecked, Delivery::Off)
                    .await;
                assert_eq!(finished, Finished::Written);
            }
            TaskState::Deleted => {
                store.delete_task(id).await.unwrap().unwrap();
            }
        }
    }

    /// `alice`'s Classify under the normal profile.
    async fn plant_alices(store: &dyn Storage, id: &str, input: Input, state: TaskState) {
        plant(store, id, Some("alice"), RunProfile::Normal, input, state).await;
    }

    fn checked(sources: Vec<CheckedSource>) -> Vec<(u32, String)> {
        sources.into_iter().map(|s| (s.part, s.head.id)).collect()
    }

    /// The error of a subject whose only source is `source`.
    async fn refusal(
        submit: &Submit, policy: &Policy, source: &str, scope: &OwnerScope,
    ) -> EngineError {
        let subject = subject_of(&[source]);
        submit
            .check_sources(&config(""), policy, &subject, scope)
            .await
            .expect_err(source)
    }

    fn assert_not_found(error: &EngineError, source: &str) {
        assert!(
            matches!(error, EngineError::UnknownSource(message)
                if message == "parts[0] (`p0`): task not found"),
            "{source}: {error:?}"
        );
    }

    #[tokio::test]
    async fn a_source_out_of_reach_is_not_found_whatever_else_is_wrong_with_it() {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let store = scratch.store();
            let policy = full_policy();
            for (id, owner, profile, input, state) in [
                (
                    "bobs",
                    Some("bob"),
                    RunProfile::Normal,
                    image(),
                    TaskState::Completed,
                ),
                (
                    "bobs-running",
                    Some("bob"),
                    RunProfile::Normal,
                    image(),
                    TaskState::Processing,
                ),
                (
                    "bobs-calibration",
                    Some("bob"),
                    RunProfile::Calibration,
                    image(),
                    TaskState::Completed,
                ),
                (
                    "bobs-text",
                    Some("bob"),
                    RunProfile::Normal,
                    Input::Text("t".into()),
                    TaskState::Completed,
                ),
                (
                    "nobodys",
                    None,
                    RunProfile::Normal,
                    image(),
                    TaskState::Completed,
                ),
                (
                    "deleted",
                    Some("alice"),
                    RunProfile::Normal,
                    image(),
                    TaskState::Deleted,
                ),
            ] {
                plant(&*store, id, owner, profile, input, state).await;
            }
            plant_judge(&*store, "nobodys-judge", Some("profiles"), "revision", None).await;
            plant_judge(&*store, "deleted-judge", Some("profiles"), "revision", None).await;
            store.delete_task("deleted-judge").await.unwrap().unwrap();

            let submit = Unrun::submit_to(store);
            for source in [
                "bobs", "bobs-running", "bobs-calibration", "bobs-text", "nobodys",
                "nobodys-judge", "deleted", "unknown",
            ] {
                assert_not_found(&refusal(&submit, &policy, source, &alice()).await, source);
            }
            for source in ["deleted", "deleted-judge", "unknown"] {
                let error = refusal(&submit, &policy, source, &OwnerScope::All).await;
                assert_not_found(&error, source);
            }
            let sources = submit
                .check_sources(
                    &config(""),
                    &policy,
                    &subject_of(&["nobodys", "bobs"]),
                    &OwnerScope::All,
                )
                .await
                .unwrap();
            assert_eq!(
                checked(sources),
                [(0, "nobodys".into()), (1, "bobs".into())],
                "{}",
                scratch.name()
            );
        })
        .await;
    }

    #[tokio::test]
    async fn a_source_has_ended_however_it_ended() {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let store = scratch.store();
            for (id, input, state) in [
                ("completed", image(), TaskState::Completed),
                ("failed", Input::Video(url()), TaskState::Failed),
                ("cancelled", image(), TaskState::Cancelled),
                ("queued", image(), TaskState::Queued),
                ("processing", image(), TaskState::Processing),
            ] {
                plant_alices(&*store, id, input, state).await;
            }
            let submit = Unrun::submit_to(store);
            let policy = full_policy();

            // A text part between the sources: the index is the part's.
            let mut subject = subject_of(&["completed", "", "failed", "cancelled"]);
            subject.parts[1].content = PartContent::Text("a post".into());
            let sources = submit
                .check_sources(&config(""), &policy, &subject, &alice())
                .await
                .unwrap();
            let states: Vec<_> = sources.iter().map(|s| (s.part, s.head.state)).collect();
            assert_eq!(
                states,
                [
                    (0, TaskState::Completed),
                    (2, TaskState::Failed),
                    (3, TaskState::Cancelled)
                ],
                "{}",
                scratch.name()
            );
            for source in ["queued", "processing"] {
                let error = refusal(&submit, &policy, source, &alice()).await;
                assert!(
                    matches!(&error, EngineError::Precondition(message)
                        if message == "parts[0] (`p0`): the task hasn't ended yet"),
                    "{}, {source}: {error:?}",
                    scratch.name()
                );
            }
        })
        .await;
    }

    #[tokio::test]
    async fn a_task_that_cant_be_a_source_is_refused_with_the_reason() {
        let scratch = Scratch::sqlite().await;
        let store = scratch.store();
        plant_judge(&*store, "judge", Some("profiles"), "revision", None).await;
        plant(
            &*store,
            "calibration",
            Some("alice"),
            RunProfile::Calibration,
            image(),
            TaskState::Completed,
        )
        .await;
        let upload = |kind| Input::Bytes {
            path: "uploads/s3cret".into(),
            kind,
        };
        for (id, input) in [
            ("text", Input::Text("s3cret".into())),
            ("text-upload", upload(MediaKind::Text)),
            ("video", Input::Video(url())),
            ("video-upload", upload(MediaKind::Video)),
            ("audio", Input::Audio(url())),
        ] {
            plant_alices(&*store, id, input, TaskState::Completed).await;
        }
        let submit = Unrun::submit_to(store);
        let mut policy = full_policy();
        policy.video = None;

        for (source, problem) in [
            ("judge", "a Judge task can't be a source"),
            (
                "calibration",
                "a task run with the calibration profile can't be a source",
            ),
            ("text", "the task classified a text; send the text itself"),
            (
                "text-upload",
                "the task classified a text; send the text itself",
            ),
            (
                "video",
                "the policy names no results for a source of kind `video`",
            ),
            (
                "video-upload",
                "the policy names no results for a source of kind `video`",
            ),
            (
                "audio",
                "the policy names no results for a source of kind `audio`",
            ),
        ] {
            let error = refusal(&submit, &policy, source, &OwnerScope::All).await;
            assert!(
                matches!(&error, EngineError::Invalid(message)
                    if message == &format!("parts[0] (`p0`): {problem}")),
                "{source}: {error:?}"
            );
        }
    }

    #[tokio::test]
    async fn the_first_bad_part_in_request_order_is_reported() {
        let scratch = Scratch::sqlite().await;
        let store = scratch.store();
        for (id, state) in [
            ("ended", TaskState::Completed),
            ("running", TaskState::Processing),
        ] {
            plant_alices(&*store, id, image(), state).await;
        }
        let submit = Unrun::submit_to(store);
        for (sources, message) in [
            (
                ["ended", "running", "unknown"],
                "parts[1] (`p1`): the task hasn't ended yet",
            ),
            (
                ["ended", "unknown", "running"],
                "parts[1] (`p1`): task not found",
            ),
        ] {
            let error = submit
                .check_sources(&config(""), &full_policy(), &subject_of(&sources), &alice())
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), message);
        }
    }

    #[tokio::test]
    async fn the_sources_are_read_in_one_call_and_none_without_a_source() {
        let scratch = Scratch::sqlite().await;
        for id in ["a", "b"] {
            plant_alices(&*scratch.store(), id, image(), TaskState::Completed).await;
        }
        let (store, gate) = Stalled::new(scratch.store());
        let submit = Unrun::submit_to(Arc::new(store));
        let policy = full_policy();

        let mut texts = subject_of(&[""]);
        texts.parts[0].content = PartContent::Text("a post".into());
        for subject in [Subject::default(), texts] {
            let sources = submit
                .check_sources(&config(""), &policy, &subject, &alice())
                .await;
            assert_eq!(sources.unwrap(), []);
        }
        assert_eq!(gate.calls(), 0);

        let sources = submit
            .check_sources(&config(""), &policy, &subject_of(&["a", "b"]), &alice())
            .await
            .unwrap();
        assert_eq!(checked(sources), [(0, "a".into()), (1, "b".into())]);
        assert_eq!(gate.calls(), 1);
    }

    #[test]
    fn text_copied_from_the_sources_counts_toward_the_subjects_size() {
        let config = config("[limits]\nmax_text = \"10b\"\nmax_subject_bytes = \"20b\"");
        let copied = |part: u32, text: &str| TaskRef {
            part,
            source_id: "s3cret".into(),
            copy: Some(SourceCopy {
                kind: MediaKind::Image,
                results: Vec::new(),
                labels: Vec::new(),
                text: Some(CopiedText {
                    text: text.into(),
                    injection: None,
                }),
            }),
        };
        let bare = TaskRef {
            copy: None,
            ..copied(2, "")
        };
        // Three part ids of 2 bytes.
        let subject = subject_of(&["a", "b", "c"]);
        let check = |second: &str| {
            let refs = [copied(0, "1234567"), copied(1, second), bare.clone()];
            Submit::check_size(&config, &subject, &refs)
        };
        check("1234567").unwrap();
        let error = check("12345678").unwrap_err();
        assert!(matches!(error, EngineError::Invalid(_)), "{error:?}");
        assert_eq!(
            error.to_string(),
            "the subject is 21 bytes with the text copied from its sources, over the \
             20-byte limit ([limits].max_subject_bytes)"
        );
    }

    #[tokio::test]
    async fn a_database_that_doesnt_answer_ends_the_check_with_a_timeout() {
        let scratch = Scratch::sqlite().await;
        let (store, gate) = Stalled::new(scratch.store());
        gate.shut();
        let checked = Unrun::submit_to(Arc::new(store))
            .check_sources(
                &config("[database]\ntimeout = 1"),
                &full_policy(),
                &subject_of(&["a"]),
                &alice(),
            )
            .await;
        assert!(matches!(
            checked,
            Err(EngineError::Storage(StorageError::Timeout(_)))
        ));
    }
}
