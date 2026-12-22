use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::Semaphore;

use super::{Call, WAIT};

/// Calls that wait until the test lets them go.
#[derive(Default)]
pub(super) struct Holds(Mutex<Vec<HoldSlot>>);

impl Holds {
    /// Hold the next `times` calls `matches` picks.
    pub(super) fn add(
        &self, times: usize, matches: impl Fn(&Call) -> bool + Send + Sync + 'static,
    ) -> Hold {
        let hold = Hold(Arc::new((Semaphore::new(0), Semaphore::new(0))));
        self.slots().push(HoldSlot {
            matches: Box::new(matches),
            left: times,
            hold: hold.clone(),
        });
        hold
    }

    /// Wait here if a hold picks `call` (which carries default results: it
    /// hasn't run yet), telling the hold the call has arrived.
    pub(super) async fn pass(&self, call: &Call) {
        let picked = self
            .slots()
            .iter_mut()
            .find(|slot| slot.left > 0 && (slot.matches)(call))
            .map(|slot| {
                slot.left -= 1;
                slot.hold.clone()
            });
        if let Some(hold) = picked {
            hold.0.0.add_permits(1);
            hold.0.1.acquire().await.unwrap().forget();
        }
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, Vec<HoldSlot>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct HoldSlot {
    matches: Box<dyn Fn(&Call) -> bool + Send + Sync>,
    left: usize,
    hold: Hold,
}

/// A hold on some calls: [`Hold::entered`] waits for one to arrive,
/// [`Hold::release`] lets one go. A held call whose caller stops waiting (a
/// timeout) is dropped, and never runs.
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

    /// Lets every held call go, and every later one it picks.
    pub(super) fn open(&self) {
        self.0.1.add_permits(Semaphore::MAX_PERMITS / 2);
    }
}
