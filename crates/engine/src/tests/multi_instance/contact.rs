//! Database contact, as the handle's load sampler reports it: an instance
//! whose link to the shared database stalls reports the database stale, and
//! only that instance; it is ok again a third of a lease after the link is
//! back.

use std::time::{Duration, Instant};

use super::{Call, LEASE, SHORT_LEASE, fleet_test, shared_fleet_test, wait_until};
use crate::dto::Database;
use crate::testing::config::CLASSIFY;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_link_makes_only_its_instance_stale() {
    shared_fleet_test(async |fleet| {
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let a = fleet.start_handle("a", &toml).await;
        let b = fleet.start_handle("b", &toml).await;
        a.recover().await;
        b.recover().await;
        for instance in [&a, &b] {
            let who = instance.who;
            wait_until(format!("{who} reports the database ok"), async || {
                matches!(instance.database(), Database::Ok { .. })
            })
            .await;
            assert!(instance.engine().lifecycle().ready_strict(), "{who}");
        }

        // A's reads of claimable tasks hang; B's don't.
        let cut = a.hold_storage(usize::MAX, |c| matches!(c, Call::Claimable));
        let cut_at = Instant::now();
        wait_until("a reports the database stale", async || {
            a.database().is_stale()
        })
        .await;
        // Two leases with no answer, then the next sample.
        assert!(cut_at.elapsed() < 2 * LEASE + Duration::from_secs(2));
        let lifecycle = a.engine().lifecycle();
        assert!(lifecycle.ready() && !lifecycle.ready_strict());
        assert_eq!(lifecycle.weight(), 1);
        assert_eq!(lifecycle.load().degraded(), ["database"]);
        // B stays in touch all along.
        for _ in 0..10 {
            assert!(matches!(b.database(), Database::Ok { .. }));
            assert!(b.engine().lifecycle().ready_strict());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // A's link is back: ok once it has been in touch for a third of a
        // lease.
        cut.open();
        let back = Instant::now();
        wait_until("a reports the database ok", async || {
            matches!(a.database(), Database::Ok { .. })
        })
        .await;
        assert!(back.elapsed() >= LEASE / 3, "{:?}", back.elapsed());
        assert!(a.engine().lifecycle().ready_strict());
        assert_eq!(a.engine().lifecycle().load().degraded(), Vec::<&str>::new());
        a.idle().await;
        b.idle().await;
    })
    .await;
}

/// Only a shared database has contact to report: on SQLite one process owns
/// the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_shared_database_reports_its_contact() {
    fleet_test(async |fleet| {
        let a = fleet.start_handle("a", CLASSIFY).await;
        a.recover().await;
        let backend = fleet.backend;
        match backend {
            "sqlite" => assert_eq!(a.database(), Database::NotShared),
            _ => {
                wait_until("a reports the database ok", async || {
                    matches!(a.database(), Database::Ok { .. })
                })
                .await;
            }
        }
        assert!(a.engine().lifecycle().ready_strict(), "{backend}");
        a.idle().await;
    })
    .await;
}
