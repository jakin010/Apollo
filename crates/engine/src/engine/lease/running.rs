use std::sync::Arc;

use super::RunCtl;
use crate::Inner;

/// A run's registration; dropping it (however the run ends) unregisters it.
pub(crate) struct Running {
    pub(super) inner: Arc<Inner>,
    pub(crate) ctl: Arc<RunCtl>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut runs = self
            .inner
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if runs
            .get(&self.ctl.task_id)
            .is_some_and(|c| Arc::ptr_eq(c, &self.ctl))
        {
            runs.remove(&self.ctl.task_id);
        }
    }
}
