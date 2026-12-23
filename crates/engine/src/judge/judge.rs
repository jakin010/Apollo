use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Config, JudgeConfig, PolicyText};
use apollo_domain::model::ModelName;
use apollo_domain::plan::Plan;
use apollo_domain::subject::JudgeName;
use apollo_policy::{Compiled, ModelFactsMap, Policy, PolicyError, PolicyFile, PolicyWarning};

use super::{JudgeCell, JudgeState, SecretWatch};
use crate::EngineError;
use crate::blocklist::Blocklists;
use crate::ext::ModelConfigExt;

/// One configured judge.
#[derive(Clone)]
pub(crate) struct Judge {
    /// The config it is a judge of, which names its models' blocklists.
    config: Arc<Config>,
    /// Where the policy was read from.
    path: String,
    /// The parsed policy, which a judge that waits for labels has too.
    file: PolicyFile,
    /// The error is the first one a check against labels from a repo gave. It
    /// stays for as long as the snapshot lives.
    compiled: Result<Compiled, PolicyError>,
    /// What is likely wrong in the policy; empty unless it is ready.
    warnings: Vec<PolicyWarning>,
    /// The most unfinished tasks the judge may have on this instance.
    pub(crate) max_queued: u32,
    /// How long a request may take when it names no deadline.
    pub(crate) default_deadline: Duration,
    pub(crate) max_deadline: Duration,
    pub(crate) cell: Arc<JudgeCell>,
}

impl Judge {
    /// The judge that `config` sets up as `judge`, its policy compiled against
    /// `facts` and not yet checked for warnings, counting in `cell`. Fails with
    /// every error of the policy, one per line.
    pub(super) fn build(
        config: &Arc<Config>, judge: &JudgeConfig, facts: &ModelFactsMap, cell: Arc<JudgeCell>,
    ) -> Result<Self, String> {
        let path = &judge.policy;
        let text = match judge.policy_text() {
            PolicyText::Text(text) => text,
            PolicyText::Unread => return Err(format!("policy `{path}` was not read")),
            PolicyText::Unreadable(reason) => {
                return Err(format!("policy `{path}` can't be read: {reason}"));
            }
        };
        let file: PolicyFile = text
            .parse()
            .map_err(|error: PolicyError| error.in_file(path).to_string())?;
        let compiled = file.compile(facts, None).map_err(|errors| {
            let lines: Vec<String> = errors
                .into_iter()
                .map(|error| error.in_file(path).to_string())
                .collect();
            lines.join("\n")
        })?;
        Ok(Self {
            config: Arc::clone(config),
            path: path.clone(),
            file,
            compiled: Ok(compiled),
            warnings: Vec::new(),
            max_queued: judge.max_queued,
            default_deadline: Duration::from_secs(judge.default_deadline_seconds.into()),
            max_deadline: Duration::from_secs(judge.max_deadline_seconds.into()),
            cell,
        })
    }

    /// How long a task may take whose request asks for `seconds`; `None` and 0
    /// ask for the default. More than the maximum is refused, not lowered.
    /// `name` is the judge's.
    pub(crate) fn deadline(
        &self, name: &JudgeName, seconds: Option<u32>,
    ) -> Result<Duration, EngineError> {
        let Some(seconds) = seconds.filter(|&seconds| seconds > 0) else {
            return Ok(self.default_deadline);
        };
        let deadline = Duration::from_secs(seconds.into());
        if deadline > self.max_deadline {
            return Err(EngineError::Invalid(format!(
                "`deadline_seconds` is {seconds}, over the maximum of {} of judge `{name}`",
                self.max_deadline.as_secs()
            )));
        }
        Ok(deadline)
    }

    /// Its state under `secret`; without one, no judge is ready.
    pub(crate) fn state(
        &self, secret: Option<&SecretWatch>, blocklists: &Blocklists,
    ) -> JudgeState {
        let Some(secret) = secret else {
            return JudgeState::Unavailable("this instance has no subject secret".into());
        };
        match secret.problem() {
            Some(reason) => JudgeState::Unavailable(reason),
            None => self.state_with_secret(blocklists),
        }
    }

    /// `reason`, why it is unavailable, as a caller may read it: what is wrong
    /// in its policy names its file, labels and thresholds, so only the status
    /// and the log say that.
    pub(crate) fn reason_for_callers(&self, reason: String) -> String {
        match &self.compiled {
            Err(error) if error.to_string() == reason => {
                "its policy doesn't fit its models' labels".into()
            }
            _ => reason,
        }
    }

    /// Its state when the database accepts the subject secret.
    pub(super) fn state_with_secret(&self, blocklists: &Blocklists) -> JudgeState {
        match &self.compiled {
            Ok(Compiled::Ready(policy)) => match self.missing_list(policy, blocklists) {
                Some(reason) => JudgeState::Unavailable(reason),
                None => JudgeState::Ready,
            },
            Ok(Compiled::Waiting(models)) => {
                let models: Vec<String> = models.iter().map(|name| format!("`{name}`")).collect();
                JudgeState::Unavailable(format!(
                    "the policy waits for the labels of {}",
                    models.join(", ")
                ))
            }
            Err(error) => JudgeState::Unavailable(error.to_string()),
        }
    }

    /// Why `policy` can't judge when a database list its models match against
    /// isn't loaded: the first such list by name.
    fn missing_list(&self, policy: &Policy, blocklists: &Blocklists) -> Option<String> {
        let mut models = policy.models();
        models.sort_by_key(|name| {
            let model = self.config.models.get(name.as_str());
            model.and_then(ModelConfigExt::database_list)
        });
        match blocklists.run_lists(&self.config, models.into_iter()) {
            Ok(_) => None,
            Err(EngineError::JudgeUnavailable(reason)) => Some(reason),
            Err(other) => Some(other.to_string()),
        }
    }

    /// The compiled policy; `None` while it waits for labels or when they
    /// failed its check.
    pub(crate) fn policy(&self) -> Option<&Policy> {
        match &self.compiled {
            Ok(Compiled::Ready(policy)) => Some(policy),
            Ok(Compiled::Waiting(_)) | Err(_) => None,
        }
    }

    /// The parsed policy file, also of a judge without a compiled policy.
    pub(crate) fn file(&self) -> &PolicyFile {
        &self.file
    }

    pub(crate) fn warnings(&self) -> &[PolicyWarning] {
        &self.warnings
    }

    /// Whether the policy waits for the labels of one of `models`.
    pub(super) fn waits_for(&self, models: &[ModelName]) -> bool {
        match &self.compiled {
            Ok(Compiled::Waiting(waiting)) => waiting.iter().any(|model| models.contains(model)),
            Ok(Compiled::Ready(_)) | Err(_) => false,
        }
    }

    /// Compiles the policy again, now that `facts` has labels it waited for.
    /// An error makes the judge, named `name` in the log, unavailable.
    pub(super) fn check_again(&mut self, name: &JudgeName, facts: &ModelFactsMap) {
        match self.file.compile(facts, None) {
            Ok(compiled) => self.compiled = Ok(compiled),
            Err(errors) => {
                if let Some(error) = errors.into_iter().next() {
                    let error = error.in_file(&self.path);
                    tracing::warn!(judge = %name, %error, "judge unavailable: its models' labels arrived and its policy doesn't fit them");
                    self.compiled = Err(error);
                }
            }
        }
    }

    /// Works out the warnings of a policy that is ready, and logs them.
    pub(super) fn find_warnings(
        &mut self, name: &JudgeName, facts: &ModelFactsMap, plans: &BTreeMap<String, Plan>,
    ) {
        if self.policy().is_none() {
            return;
        }
        self.warnings = self.file.warnings(facts, plans, None);
        for warning in &self.warnings {
            tracing::warn!(judge = %name, file = %self.path, %warning, "the judge's policy is likely wrong");
        }
    }
}
