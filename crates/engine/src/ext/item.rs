use apollo_domain::{Item, ModelState};

pub(crate) trait ItemExt {
    /// Whether a model already reached `Done` for this item (used to skip on resume).
    fn model_done(&self, label: &str) -> bool;
}

impl ItemExt for Item {
    fn model_done(&self, label: &str) -> bool {
        matches!(
            self.results.get(label),
            Some(r) if matches!(r.state, ModelState::Done | ModelState::Skipped)
        )
    }
}
