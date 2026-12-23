use std::collections::BTreeMap;
use std::fmt;

use super::TaskSpec;
use crate::error::{Result, StorageError};

/// What a task runs over: its input or subject, and the client's passthrough, which is
/// echoed in webhooks only.
#[derive(Clone, PartialEq)]
pub struct TaskInput {
    pub input: TaskSpec,
    pub passthrough: BTreeMap<String, String>,
}

impl TaskInput {
    pub fn new(input: impl Into<TaskSpec>) -> Self {
        Self {
            input: input.into(),
            passthrough: BTreeMap::new(),
        }
    }

    /// The stored `spec_json` and `passthrough_json` of the task `task_id`
    /// read back.
    pub(crate) fn from_stored(
        task_id: &str, spec_json: &str, passthrough_json: Option<&str>,
    ) -> Result<Self> {
        Ok(Self {
            input: TaskSpec::from_stored(task_id, spec_json)?,
            passthrough: Self::passthrough_from_stored(task_id, passthrough_json)?,
        })
    }

    /// The stored `passthrough_json` of the task `task_id` read back: empty
    /// when `None`.
    pub(crate) fn passthrough_from_stored(
        task_id: &str, json: Option<&str>,
    ) -> Result<BTreeMap<String, String>> {
        match json {
            Some(json) => serde_json::from_str(json)
                .map_err(|_| StorageError::unreadable(task_id, "passthrough")),
            None => Ok(BTreeMap::new()),
        }
    }

    pub(crate) fn spec_json(&self) -> Result<String> {
        self.input.to_json()
    }

    /// The stored passthrough (`None` when empty).
    pub(crate) fn passthrough_json(&self) -> Result<Option<String>> {
        if self.passthrough.is_empty() {
            Ok(None)
        } else {
            Ok(Some(serde_json::to_string(&self.passthrough)?))
        }
    }
}

// The passthrough is the client's own data, its keys too: only the number of
// entries is shown.
impl fmt::Debug for TaskInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { input, passthrough } = self;
        f.debug_struct("TaskInput")
            .field("input", input)
            .field("passthrough", &passthrough.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use apollo_domain::Input;

    use super::*;

    #[test]
    fn debug_shows_the_number_of_passthrough_entries_not_their_keys_or_values() {
        let mut input = TaskInput::new(Input::Text("s3cret".into()));
        input.passthrough.insert("k3y".into(), "valu3".into());
        assert_eq!(
            format!("{input:?}"),
            "TaskInput { input: Text(6 bytes), passthrough: 1 }"
        );
        let pretty = format!("{input:#?}");
        for hidden in ["s3cret", "k3y", "valu3"] {
            assert!(!pretty.contains(hidden), "`{hidden}` in {pretty}");
        }
    }
}
