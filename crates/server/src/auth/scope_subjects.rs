use std::collections::HashSet;
use std::sync::{Arc, PoisonError, RwLock};

use super::caller::Scopes;

/// The subjects each `[auth.scopes]` scope grants, and the config
/// generation they come from. Clones share one set, so a reload that
/// [replaces](Self::replace) it reaches the running interceptor at its next
/// call.
#[derive(Debug, Clone, Default)]
pub struct ScopeSubjects(Arc<RwLock<InForce>>);

#[derive(Debug, Default)]
struct InForce {
    generation: u64,
    subjects: Subjects,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Subjects {
    admin: HashSet<String>,
    blocklist: HashSet<String>,
    calibrator: HashSet<String>,
}

impl Subjects {
    fn new(admin: &[String], blocklist: &[String], calibrator: &[String]) -> Self {
        Self {
            admin: admin.iter().cloned().collect(),
            blocklist: blocklist.iter().cloned().collect(),
            calibrator: calibrator.iter().cloned().collect(),
        }
    }
}

impl ScopeSubjects {
    /// The subjects of the config of `generation`.
    pub fn new(
        generation: u64, admin: &[String], blocklist: &[String], calibrator: &[String],
    ) -> Self {
        Self(Arc::new(RwLock::new(InForce {
            generation,
            subjects: Subjects::new(admin, blocklist, calibrator),
        })))
    }

    /// Put the subjects of the config of `generation` in force, for every
    /// clone, unless a newer generation is in force already (reloads can
    /// finish in any order). Returns whether that changed the subjects.
    pub fn replace(
        &self, generation: u64, admin: &[String], blocklist: &[String], calibrator: &[String],
    ) -> bool {
        let next = Subjects::new(admin, blocklist, calibrator);
        let mut current = self.0.write().unwrap_or_else(PoisonError::into_inner);
        if generation <= current.generation {
            return false;
        }
        current.generation = generation;
        if current.subjects == next {
            return false;
        }
        current.subjects = next;
        true
    }

    /// The scopes `subject` holds now.
    pub(super) fn of(&self, subject: &str) -> Scopes {
        let current = &self
            .0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .subjects;
        Scopes {
            admin: current.admin.contains(subject),
            blocklist: current.blocklist.contains(subject),
            calibrator: current.calibrator.contains(subject),
        }
    }
}
