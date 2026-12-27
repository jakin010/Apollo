use std::time::{Duration, Instant};

/// The longest any one wait may take before the test fails.
pub(crate) const WAIT: Duration = Duration::from_secs(20);

/// Whether `done` turned true within `limit`, looking every 5 ms.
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

/// Whether `done`, asked every 5 ms, turned true within 30 seconds.
pub(crate) async fn until(mut done: impl AsyncFnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done().await {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    true
}
