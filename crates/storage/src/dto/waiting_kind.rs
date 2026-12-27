use apollo_domain::subject::JudgeName;
use apollo_domain::task::TaskKind;

use crate::error::Result;

/// What a waiting task needs somebody to know: its plan, and its judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingKind {
    pub kind: TaskKind,
    /// The judge of a Judge task.
    pub judge: Option<JudgeName>,
    pub revision: String,
}

impl WaitingKind {
    /// From the stored columns. One that can't be read is left out, and
    /// logged.
    pub(crate) fn all_from_stored(
        rows: impl IntoIterator<Item = (String, Option<String>, String)>,
    ) -> Vec<Self> {
        rows.into_iter()
            .filter_map(|(kind, judge, revision)| {
                Self::from_stored(&kind, judge, &revision)
                    .inspect_err(|error| {
                        tracing::warn!(%revision, %error, "the clean-up can't read waiting tasks");
                    })
                    .ok()
            })
            .collect()
    }

    fn from_stored(kind: &str, judge: Option<String>, revision: &str) -> Result<Self> {
        Ok(Self {
            kind: kind.parse()?,
            judge: judge.map(JudgeName::try_from).transpose()?,
            revision: revision.to_string(),
        })
    }
}
