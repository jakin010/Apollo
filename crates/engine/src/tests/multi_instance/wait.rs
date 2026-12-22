use std::fmt::Display;
use std::time::{Duration, Instant};

/// How long a test waits for something to happen before it fails.
pub(super) const WAIT: Duration = Duration::from_secs(30);

/// Wait until `done`, failing the test after [`WAIT`].
pub(super) async fn wait_until(what: impl Display, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done().await {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
