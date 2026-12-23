use std::path::Path;

use apollo_domain::subject::JudgeName;
use apollo_policy::{ModelFactsMap, PolicyError, PolicyFile};
use serde::{Deserialize, Serialize};

use super::PolicyText;
use crate::config::defaults;

/// A judge (`[judges.<name>]`): the policy it judges subjects by, and its limits.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct JudgeConfig {
    /// Path of the policy file, relative to the config file.
    pub policy: String,
    /// The most unfinished tasks this judge may have on an instance, running ones
    /// included.
    #[serde(default = "crate::config::defaults::judge_max_queued")]
    pub max_queued: u32,
    /// Seconds a request may take when it names no deadline.
    #[serde(default = "crate::config::defaults::judge_default_deadline_seconds")]
    pub default_deadline_seconds: u32,
    /// The longest deadline a request may ask for, in seconds.
    #[serde(default = "crate::config::defaults::judge_max_deadline_seconds")]
    pub max_deadline_seconds: u32,
    #[serde(skip)]
    policy_text: PolicyText,
}

impl JudgeConfig {
    /// A judge by the policy `text` of the file `policy`, every other setting
    /// at its default.
    pub fn new(policy: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            policy: policy.into(),
            max_queued: defaults::judge_max_queued(),
            default_deadline_seconds: defaults::judge_default_deadline_seconds(),
            max_deadline_seconds: defaults::judge_max_deadline_seconds(),
            policy_text: PolicyText::Text(text.into()),
        }
    }

    pub fn policy_text(&self) -> &PolicyText {
        &self.policy_text
    }

    /// Sets the policy's text without its file, for a config that isn't
    /// loaded from one.
    pub fn set_policy_text(&mut self, text: impl Into<String>) {
        self.policy_text = PolicyText::Text(text.into());
    }

    /// Reads the policy file. A failure is kept for [`crate::Config::validate`]
    /// to report.
    pub(crate) fn read_policy(&mut self) {
        self.policy_text = PolicyText::read(Path::new(&self.policy));
    }

    /// Collect the judge's own problems, and its policy's against the models
    /// `facts` tells of.
    pub(crate) fn validate(&self, name: &str, facts: &ModelFactsMap, errs: &mut Vec<String>) {
        if let Err(e) = name.parse::<JudgeName>() {
            errs.push(format!("judges.{name}: {e}"));
        }
        match &self.policy_text {
            PolicyText::Text(text) => {
                let problems = Self::policy_errors(text, facts);
                errs.extend(problems.into_iter().map(|problem| {
                    let problem = problem.in_file(&self.policy);
                    format!("judges.{name}: {problem}")
                }));
            }
            PolicyText::Unread => errs.push(format!(
                "judges.{name}.policy `{}` was not read",
                self.policy
            )),
            PolicyText::Unreadable(reason) => errs.push(format!(
                "judges.{name}.policy `{}` can't be read: {reason}",
                self.policy
            )),
        }
        for (key, value) in [
            ("max_queued", self.max_queued),
            ("default_deadline_seconds", self.default_deadline_seconds),
            ("max_deadline_seconds", self.max_deadline_seconds),
        ] {
            if value == 0 {
                errs.push(format!("judges.{name}.{key} must be at least 1"));
            }
        }
        // A maximum of 0 is already reported.
        if self.max_deadline_seconds > 0
            && self.default_deadline_seconds > self.max_deadline_seconds
        {
            errs.push(format!(
                "judges.{name}.default_deadline_seconds ({}) is above max_deadline_seconds ({})",
                self.default_deadline_seconds, self.max_deadline_seconds
            ));
        }
    }

    /// What is wrong in a policy. Labels that aren't known yet are no problem.
    fn policy_errors(text: &str, facts: &ModelFactsMap) -> Vec<PolicyError> {
        let compiled = text
            .parse::<PolicyFile>()
            .map_err(|problem| vec![problem])
            .and_then(|policy| policy.compile(facts, None));
        compiled.err().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_judge_has_the_defaults_of_one_in_a_config_file() {
        let mut written: JudgeConfig =
            serde_json::from_value(serde_json::json!({ "policy": "p.toml" })).unwrap();
        written.set_policy_text("sets = []");
        assert_eq!(JudgeConfig::new("p.toml", "sets = []"), written);
    }
}
