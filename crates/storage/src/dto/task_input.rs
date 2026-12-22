use std::collections::BTreeMap;
use std::fmt;

use apollo_domain::Input;

use crate::error::Result;

/// What a task runs over: its input, and the client's passthrough, which is
/// echoed in webhooks only.
#[derive(Clone, PartialEq)]
pub struct TaskInput {
    pub input: Input,
    pub passthrough: BTreeMap<String, String>,
}

impl TaskInput {
    pub fn new(input: Input) -> Self {
        Self {
            input,
            passthrough: BTreeMap::new(),
        }
    }

    /// A stored `spec_json` and `passthrough_json` read back.
    pub(crate) fn from_stored(spec_json: &str, passthrough_json: Option<&str>) -> Result<Self> {
        Ok(Self {
            input: serde_json::from_str(spec_json)?,
            passthrough: match passthrough_json {
                Some(json) => serde_json::from_str(json)?,
                None => BTreeMap::new(),
            },
        })
    }

    pub(crate) fn spec_json(&self) -> Result<String> {
        Ok(serde_json::to_string(&self.input)?)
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

// The passthrough is the client's own data: only its keys are shown.
impl fmt::Debug for TaskInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskInput")
            .field("input", &self.input)
            .field("passthrough", &self.passthrough.keys().collect::<Vec<_>>())
            .finish()
    }
}
