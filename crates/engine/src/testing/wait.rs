use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::Task;
use apollo_storage::Storage;

/// The longest any one wait may take before the test fails.
pub(crate) const WAIT: Duration = Duration::from_secs(20);

/// Whether `done` turned true within `limit`, looking every 5 ms.
#[cfg(test)]
pub(crate) async fn wait_within(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    true
}

/// The task `id` once it finished; the test fails after 20 seconds.
pub async fn wait_terminal(storage: &Arc<dyn Storage>, id: &str) -> Task {
    let deadline = Instant::now() + WAIT;
    loop {
        let task = storage.get_task(id).await.unwrap().unwrap();
        if task.state.is_terminal() {
            return task;
        }
        assert!(Instant::now() < deadline, "{id} didn't finish");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
