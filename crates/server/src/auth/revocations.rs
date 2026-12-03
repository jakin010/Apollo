use std::collections::HashSet;

use apollo_domain::Revocation;
use async_trait::async_trait;

/// The revoked token ids and subjects currently in force.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Revocations {
    pub(super) ids: HashSet<String>,
    pub(super) subjects: HashSet<String>,
}

impl Revocations {
    pub(super) fn parse(text: &str) -> (Self, Vec<String>) {
        let mut out = Revocations::default();
        let mut problems = Vec::new();
        for (n, line) in text.lines().enumerate() {
            match Revocation::parse_line(line) {
                Ok(Some(Revocation::Id(id))) => {
                    out.ids.insert(id);
                }
                Ok(Some(Revocation::Subject(s))) => {
                    out.subjects.insert(s);
                }
                Ok(None) => {}
                Err(e) => problems.push(format!("line {}: {e}", n + 1)),
            }
        }
        (out, problems)
    }

    pub(super) fn revokes(&self, subject: &str, token_id: Option<&str>) -> bool {
        self.subjects.contains(subject) || token_id.is_some_and(|id| self.ids.contains(id))
    }

    pub(super) fn from_list(list: Vec<Revocation>) -> Self {
        let mut out = Revocations::default();
        for r in list {
            match r {
                Revocation::Id(id) => out.ids.insert(id),
                Revocation::Subject(s) => out.subjects.insert(s),
            };
        }
        out
    }

    pub(super) fn union(&self, other: &Revocations) -> Self {
        Revocations {
            ids: self.ids.union(&other.ids).cloned().collect(),
            subjects: self.subjects.union(&other.subjects).cloned().collect(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.ids.len() + self.subjects.len()
    }
}

/// Where the revocations of instances sharing a database are read from.
// `async_trait` marks the boxed-future methods `#[must_use]`; clippy >= 1.99
// reports that as `double_must_use`.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait RevocationSource: Send + Sync + 'static {
    /// Every revocation stored now.
    async fn revocations(&self) -> Result<Vec<Revocation>, String>;
}
