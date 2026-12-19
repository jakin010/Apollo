use std::fmt::Display;

use crate::testing::{WAIT, wait_within};

/// Wait until `done`, failing the test after [`WAIT`].
pub(super) async fn wait_until(what: impl Display, mut done: impl FnMut() -> bool) {
    assert!(
        wait_within(WAIT, &mut done).await,
        "timed out waiting until {what}"
    );
}
