use std::fmt;

use apollo_config::Config;
use apollo_domain::place::Place;
use apollo_domain::subject::{AttributeValue, Subject};
use apollo_domain::task::{RunProfile, Task, TaskKind, WorkClass};
use apollo_storage::dto::{NewJudge, OwnerScope, TaskInput, TaskSpec};

use super::persist::Stored;
use super::{Classified, JudgeSubmission, Submit};
use crate::admission::{Admission, NewWork};
use crate::error::EngineError;
use crate::judge::JudgeState;
use crate::live::Live;

impl Submit {
    /// Stores a Judge task owned by `owner`, with the compiled policy of its
    /// judge in `live` as its revision and a copy of what it needs of its
    /// sources, which must be in `scope`. It starts at once or waits in the line,
    /// as [`Submit::classify`] has it.
    ///
    /// A `request_id` that `owner` used before is answered first (see
    /// [`Submit::repeat_of`]), whatever became of the judge, its policy or the
    /// sources. A refused submission stores no task and holds no place
    /// under a limit, and its error repeats nothing of the subject but part ids.
    pub(crate) async fn judge(
        &self, live: &Live, submission: JudgeSubmission, owner: Option<String>, scope: &OwnerScope,
    ) -> Result<Classified, EngineError> {
        let Some((secret, watch)) = &self.secret else {
            return Err(EngineError::UnknownJudge(submission.judge));
        };
        let config = &live.config;
        let request_hash = submission.request_hash(secret);
        let JudgeSubmission {
            judge: name,
            subject_key,
            subject,
            metadata,
            passthrough,
            request_id,
            deadline_seconds,
        } = submission;
        let earlier = self.repeat_of(
            TaskKind::Judge,
            owner.as_deref(),
            request_id.as_deref(),
            request_hash.as_str(),
        );
        if let Some(id) = Submit::within(config, earlier).await? {
            return Ok(Classified::existing(id));
        }

        let Some(judge) = live.judges.get(&name) else {
            return Err(EngineError::UnknownJudge(name));
        };
        let policy = match (judge.state(Some(watch), &self.blocklists), judge.policy()) {
            (JudgeState::Ready, Some(policy)) => policy,
            (JudgeState::Unavailable(reason), _) => {
                let reason = judge.reason_for_callers(reason);
                return Err(EngineError::JudgeUnavailable(format!("`{name}`: {reason}")));
            }
            (JudgeState::Loading | JudgeState::Ready, _) => {
                return Err(EngineError::JudgeUnavailable(format!(
                    "`{name}` is loading"
                )));
            }
        };
        policy
            .check_request(&subject)
            .map_err(|problem| EngineError::Invalid(problem.message(&name)))?;
        Self::check_limits(config, &subject)?;
        let deadline = judge.deadline(&name, deadline_seconds)?;

        Admission::check_memory(live)?;
        let accepted = self.counts.accept(NewWork::Judge(name.clone())).await?;
        let refs = self
            .resolve(live, policy, &subject, scope, &self.blocklists)
            .await?;

        let task = Task {
            class: WorkClass::Bulk,
            place: Place::Main,
            judge: Some(name),
            request_id,
            request_hash: Some(request_hash.into()),
            metadata,
            ..Task::new(
                uuid::Uuid::new_v4().to_string(),
                TaskKind::Judge,
                policy.revision(),
                RunProfile::Normal,
                owner,
            )
        };
        self.counts.keep_fresh().await?;
        let start = self.runs.start_now(&task, &policy.screens.model_labels());
        let stored = Stored {
            task,
            revision: policy.to_json().into_bytes(),
            input: TaskInput {
                input: TaskSpec::Subject(subject),
                passthrough,
            },
            judge: Some(NewJudge {
                subject_key_hash: secret.subject_key_hash(subject_key.as_str()),
                secret_id: secret.id().clone(),
                deadline,
                refs,
            }),
            upload: None,
            accepted,
            start,
        };
        self.persist(config, stored).await
    }

    /// Refuses a subject with too many parts, a text over `[limits].max_text`,
    /// or too many bytes. Its attributes' names must be the policy's by now:
    /// an error may name one.
    fn check_limits(config: &Config, subject: &Subject) -> Result<(), EngineError> {
        let limits = &config.limits;
        let parts = subject.parts.len();
        if parts > limits.max_subject_parts as usize {
            return Err(EngineError::Invalid(format!(
                "the subject has {parts} parts, over the limit of {} ([limits].max_subject_parts)",
                limits.max_subject_parts
            )));
        }
        let max = limits.max_text_bytes().unwrap_or(u64::MAX);
        let check = |place: fmt::Arguments<'_>, text: &str| match text.len() as u64 {
            size if size > max => Err(EngineError::Invalid(format!(
                "{place} is {size} bytes, over the {max}-byte limit ([limits].max_text)"
            ))),
            _ => Ok(()),
        };
        for (index, field) in subject.fields.iter().enumerate() {
            check(format_args!("the text of fields[{index}]"), &field.text)?;
        }
        for (index, part) in subject.parts.iter().enumerate() {
            let text = part.content.text().unwrap_or_default();
            check(
                format_args!("the text of parts[{index}] (`{}`)", part.id),
                text,
            )?;
        }
        for (name, value) in &subject.attributes {
            if let AttributeValue::Text(text) = value {
                check(format_args!("attribute `{name}`"), text)?;
            }
        }
        Self::check_size(config, subject, &[])
    }
}
