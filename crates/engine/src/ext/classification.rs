use apollo_domain::Classification;

use crate::error::EngineError;

pub(crate) trait ClassificationExt {
    /// Refuse this classification from a run of model `label` that matches no
    /// database list, should it carry hashes left for one: they came from a
    /// worker built for a database list, and passing them on would read as
    /// matching nothing. The run's worker and config come from one snapshot, so
    /// this doesn't happen; if it does, the model fails as unavailable (and is
    /// tried again) rather than answer.
    fn refuse_unmatched(&self, label: &str) -> Result<(), EngineError>;
}

impl ClassificationExt for Classification {
    fn refuse_unmatched(&self, label: &str) -> Result<(), EngineError> {
        if !self.match_hashes.is_empty() {
            return Err(EngineError::model_unavailable(format!(
                "model '{label}' gave hashes for a database blocklist, but this run matches none \
                 (its config changed while it ran)"
            )));
        }
        Ok(())
    }
}

/// Refuses a batch when any of it would be refused.
impl ClassificationExt for [Classification] {
    fn refuse_unmatched(&self, label: &str) -> Result<(), EngineError> {
        self.iter().try_for_each(|c| c.refuse_unmatched(label))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_left_for_a_database_list_are_never_passed_on_unmatched() {
        let clear = Classification::default();
        assert!(clear.refuse_unmatched("hash").is_ok());
        let left = Classification {
            match_hashes: vec![[1, 2, 3, 4]],
            ..Classification::default()
        };
        let err = left.refuse_unmatched("hash").unwrap_err();
        assert!(
            matches!(err, EngineError::ModelUnavailable { message: ref m, .. } if m.contains("model 'hash'")),
            "{err:?}"
        );

        assert!(
            [clear.clone(), clear.clone()]
                .refuse_unmatched("hash")
                .is_ok()
        );
        let err = [clear, left].refuse_unmatched("hash").unwrap_err();
        assert!(
            matches!(err, EngineError::ModelUnavailable { message: ref m, .. } if m.contains("model 'hash'")),
            "{err:?}"
        );
    }
}
