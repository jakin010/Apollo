use std::fmt;
use std::time::Duration;

use apollo_domain::privacy::{KeyedHash, SecretId};

use super::TaskRef;

/// What the store keeps of a new Judge task beside the [`Task`], which names
/// the judge and the class.
///
/// [`Task`]: apollo_domain::task::Task
#[derive(Clone, PartialEq)]
pub struct NewJudge {
    pub subject_key_hash: KeyedHash,
    /// Names the secret that made the task's keyed hashes.
    pub secret_id: SecretId,
    /// How long the task may take, from its create on the database's clock.
    pub deadline: Duration,
    /// At most one per part.
    pub refs: Vec<TaskRef>,
}

impl NewJudge {
    pub(crate) fn deadline_ms(&self) -> i64 {
        self.deadline.as_millis() as i64
    }
}

// A subject can have hundreds of sources: only their number is shown.
impl fmt::Debug for NewJudge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            subject_key_hash,
            secret_id,
            deadline,
            refs,
        } = self;
        f.debug_struct("NewJudge")
            .field("subject_key_hash", subject_key_hash)
            .field("secret_id", secret_id)
            .field("deadline", deadline)
            .field("refs", &refs.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use apollo_domain::MediaKind;
    use apollo_domain::privacy::SubjectSecret;
    use apollo_domain::subject::{CopiedText, SourceCopy};

    use super::*;

    #[test]
    fn debug_shows_the_number_of_refs_and_no_whole_hash() {
        let secret = SubjectSecret::for_try();
        let judge = NewJudge {
            subject_key_hash: secret.subject_key_hash("s3cret-user"),
            secret_id: secret.id().clone(),
            deadline: Duration::from_secs(60),
            refs: vec![TaskRef {
                part: 0,
                source_id: "t1".into(),
                copy: Some(SourceCopy {
                    kind: MediaKind::Image,
                    results: Vec::new(),
                    labels: Vec::new(),
                    text: Some(CopiedText {
                        text: "s3cret text".into(),
                        injection: None,
                    }),
                }),
            }],
        };
        let shown = format!("{judge:?}");
        assert!(shown.ends_with("deadline: 60s, refs: 1 }"), "{shown}");
        for hidden in ["s3cret", judge.subject_key_hash.as_str()] {
            assert!(!shown.contains(hidden), "`{hidden}` in {shown}");
        }
    }
}
