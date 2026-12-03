use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::ListHandle;

/// The lists this instance keeps copies of.
#[derive(Default)]
pub(crate) struct Blocklists(Mutex<BTreeMap<String, Arc<ListHandle>>>);

impl Blocklists {
    /// The handle of list `name`, made on first use.
    pub(crate) fn handle(&self, name: &str) -> Arc<ListHandle> {
        Arc::clone(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(name.to_string())
                .or_insert_with(|| Arc::new(ListHandle::new(name))),
        )
    }

    /// Drop the copies of the lists `keep` is false for.
    pub(crate) fn retain(&self, keep: impl Fn(&str) -> bool) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|name, _| keep(name));
    }
}
