use std::collections::BTreeMap;
use std::sync::Mutex;

/// Counters keyed by a small set of label values.
#[derive(Default)]
pub(crate) struct CounterVec(Mutex<BTreeMap<Vec<&'static str>, u64>>);

impl CounterVec {
    pub(crate) fn inc(&self, labels: &[&'static str]) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(labels.to_vec())
            .or_default() += 1;
    }

    /// Give `labels` a series at 0, if it has none yet.
    pub(crate) fn touch(&self, labels: &[&'static str]) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(labels.to_vec())
            .or_default();
    }

    pub(crate) fn snapshot(&self) -> Vec<(Vec<&'static str>, u64)> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    }
}
