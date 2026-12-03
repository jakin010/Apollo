use std::sync::{Arc, Mutex};

use tokio::sync::Semaphore;

use super::Call;
use crate::testing::WAIT;

/// Calls that wait until the test lets them go.
#[derive(Default)]
pub(super) struct Holds(Mutex<Vec<HoldSlot>>);

impl Holds {
    pub(super) fn add(
        &self, times: usize, matches: impl Fn(&Call) -> bool + Send + Sync + 'static,
    ) -> Hold {
        let hold = Hold(Arc::new((Semaphore::new(0), Semaphore::new(0))));
        self.0.lock().unwrap().push(HoldSlot {
            matches: Box::new(matches),
            left: times,
            hold: hold.clone(),
        });
        hold
    }

    /// The hold that picks `call` (which carries default results: it hasn't
    /// run yet), if any, told the call has arrived.
    pub(super) fn pick(&self, call: &Call) -> Option<Hold> {
        let mut slots = self.0.lock().unwrap();
        let hold = slots
            .iter_mut()
            .find(|s| s.left > 0 && (s.matches)(call))
            .map(|s| {
                s.left -= 1;
                s.hold.clone()
            })?;
        hold.0.0.add_permits(1);
        Some(hold)
    }

    /// Wait here if a hold picks `call`.
    pub(super) async fn pass(&self, call: &Call) {
        if let Some(hold) = self.pick(call) {
            hold.wait().await;
        }
    }
}

struct HoldSlot {
    matches: Box<dyn Fn(&Call) -> bool + Send + Sync>,
    left: usize,
    hold: Hold,
}

/// A hold on some calls: [`Hold::entered`] waits for one to arrive,
/// [`Hold::release`] lets one go, [`Hold::open`] all of them. A held call whose
/// caller stops waiting (a timeout) is dropped, and never runs, unless the hold
/// is detached ([`Instance::hold_storage_detached`]).
#[derive(Clone)]
pub(super) struct Hold(Arc<(Semaphore, Semaphore)>);

impl Hold {
    pub(super) async fn entered(&self, what: &str) {
        tokio::time::timeout(WAIT, self.0.0.acquire())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting until {what}"))
            .unwrap()
            .forget();
    }

    pub(super) fn release(&self) {
        self.0.1.add_permits(1);
    }

    /// Wait until the test lets this call go.
    pub(super) async fn wait(&self) {
        self.0.1.acquire().await.unwrap().forget();
    }

    /// Let every held call go, and every later one it picks.
    pub(super) fn open(&self) {
        self.0.1.add_permits(1 << 20);
    }
}
