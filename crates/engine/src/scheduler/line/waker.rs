use std::sync::Arc;

use tokio::sync::Notify;

use super::BoundDrops;

/// Tells a [`Line`](super::Line) that there may be more for it to take.
#[derive(Clone)]
pub(crate) struct LineWaker {
    put: Arc<Notify>,
    drops: BoundDrops,
}

impl LineWaker {
    pub(super) fn new(put: Arc<Notify>, drops: BoundDrops) -> Self {
        Self { put, drops }
    }

    /// This main put a task into the line.
    pub(crate) fn task_waits(&self) {
        self.put.notify_one();
    }

    /// This main can run what it couldn't before.
    pub(crate) fn can_run_more(&self) {
        self.drops.drop_all();
        self.put.notify_one();
    }
}
