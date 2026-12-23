use serde::{Deserialize, Serialize};

use super::{AbstainReason, JudgedLabel};

/// One of the policy's label sets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JudgedSet {
    pub id: String,
    pub kind: SetKind,
    pub about: SetAbout,
    /// In the policy's order; a single set's abstain label comes last.
    pub labels: Vec<JudgedLabel>,
    /// Why a single set abstained; it does so as a whole. A multi set's labels
    /// abstain one by one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abstained: Option<AbstainReason>,
}

impl JudgedSet {
    /// A single set abstains when all its labels do for one reason.
    pub fn abstain_as_a_whole(&mut self) {
        if self.kind == SetKind::Single {
            let reason = self.labels.first().and_then(|label| label.abstained);
            let is_shared = self.labels.iter().all(|label| label.abstained == reason);
            self.abstained = reason.filter(|_| is_shared);
        }
    }
}

/// How many labels of a set can hold at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetKind {
    /// Exactly one.
    Single,
    /// Any number.
    Multi,
}

/// What a set's labels describe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetAbout {
    /// Who or what the subject is.
    Subject,
    /// What the subject's fields and parts show or say.
    Content,
}
