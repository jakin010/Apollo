use apollo_config::{ConfigError, JudgeConfig, PolicyText};
use apollo_policy::{PolicyError, PolicyFile};

pub(crate) trait JudgeConfigExt {
    /// The judge's policy, not yet checked against the models.
    fn parsed_policy(&self) -> Result<PolicyFile, ConfigError>;
}

impl JudgeConfigExt for JudgeConfig {
    fn parsed_policy(&self) -> Result<PolicyFile, ConfigError> {
        let file = &self.policy;
        let refused = |why: String| ConfigError::Policy(format!("policy `{file}` {why}"));
        match self.policy_text() {
            PolicyText::Text(text) => text
                .parse()
                .map_err(|error: PolicyError| ConfigError::Policy(error.in_file(file).to_string())),
            PolicyText::Unread => Err(refused("was not read".into())),
            PolicyText::Unreadable(reason) => Err(refused(format!("can't be read: {reason}"))),
        }
    }
}
