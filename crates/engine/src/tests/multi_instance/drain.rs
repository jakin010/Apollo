//! Draining before a stop: a draining instance still runs what it is sent but
//! takes nothing over from other instances, and a stop that can't reach the
//! database ends at the hand-back limit. A drain by hand (`apollo drain`)
//! takes nothing over either, until it is undone.

use std::time::{Duration, Instant};

use apollo_domain::TaskState;

use super::{Call, LEASE, Origin, Reply, SHORT_LEASE, fleet_test};
use crate::testing::{NSFW, REDELIVERY};
use crate::{Database, HAND_BACK_LIMIT, Submission};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draining_instance_takes_nothing_over() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let toml = format!("{REDELIVERY}{SHORT_LEASE}{NSFW}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        let a = fleet.start("a", &format!("{SHORT_LEASE}{NSFW}")).await;
        // A dies running one task and delivering another's finished webhook,
        // while B drains.
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let _download = origin.next("a downloads the input").await;
        let hold = a.hold_finished_webhook();
        let w = a.submit(Submission::local_file()).await.id;
        hold.entered("a delivers the finished webhook").await;
        assert!(b.engine.lifecycle().drain());
        a.crash();

        // Both claims lapse within a lease: B, settled, takes neither over.
        let taken = origin.next_within(4 * LEASE).await;
        assert!(taken.is_none(), "B took the task over while draining");
        let claims = |f: fn(&Call) -> bool| fleet.log.count(|who, c| who == "b" && f(c));
        assert_eq!(
            (
                claims(|c| matches!(c, Call::Claim(..))),
                claims(|c| matches!(c, Call::ClaimWebhooks(_)))
            ),
            (0, 0),
            "(B's task claims, B's webhook claims)"
        );

        // An instance that isn't draining takes both.
        let c = fleet.start("c", &toml).await;
        c.recover().await;
        origin
            .next("c takes the task over")
            .await
            .reply(Reply::Garbage);
        fleet.log.delivered("c", &t).await;
        fleet.log.delivered("c", &w).await;
        c.wait_idle().await;
        assert_eq!(
            (
                fleet.log.finished(&t),
                fleet.log.finished(&w),
                fleet.db.attempts(&t).await
            ),
            (
                vec![("c", TaskState::Failed)],
                vec![("c", TaskState::Failed)],
                1
            ),
            "(finished webhooks of the task, of the other task, the task's attempts)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_on_a_stalled_link_ends_within_the_limit() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{NSFW}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        let a = fleet.start("a", &toml).await;
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let download_a = origin.next("a downloads the input").await;

        // A's link stalls as it stops: its renewals and its hand-back hang.
        let _cut = a.hold_storage(usize::MAX, Call::is_renewal_or_hand_back);
        let started = Instant::now();
        let handed_back = a.on(|e| async move { e.hand_back().await }).await;
        let took = started.elapsed();
        assert!(!handed_back);
        assert!(
            took >= HAND_BACK_LIMIT && took < HAND_BACK_LIMIT + Duration::from_secs(1),
            "gave up after {took:?}"
        );
        a.crash();

        // Its claim lapses, and the takeover counts an attempt.
        let download_b = origin.next("b takes the task over").await;
        download_a.reply(Reply::Garbage);
        download_b.reply(Reply::Garbage);
        fleet.log.delivered("b", &t).await;
        b.wait_idle().await;
        assert_eq!(
            (fleet.db.attempts(&t).await, fleet.log.finished(&t)),
            (1, vec![("b", TaskState::Failed)]),
            "(attempts, finished webhooks)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_drained_instance_takes_nothing_over_until_undrained() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{NSFW}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        let a = fleet.start("a", &toml).await;
        // A dies running a task while B is drained.
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let download_a = origin.next("a downloads the input").await;
        let lc = b.engine.lifecycle();
        assert!(lc.set_drained(true));
        a.crash();

        // The claim lapses within a lease: B doesn't take it, however long,
        // but stays in touch with the database meanwhile.
        let taken = origin.next_within(4 * LEASE).await;
        assert!(taken.is_none(), "B took the task over while drained");
        let claims = fleet
            .log
            .count(|who, c| who == "b" && matches!(c, Call::Claim(..)));
        assert_eq!(claims, 0, "B's task claims");
        assert!(
            matches!(lc.load().database, Database::Ok { .. }),
            "{:?}",
            lc.load().database
        );
        assert!(!lc.ready() && !lc.ready_strict());

        // Undrained, it takes the task over, counting the crash's attempt.
        assert!(lc.set_drained(false));
        let download_b = origin.next("b takes the task over").await;
        download_a.reply(Reply::Garbage);
        download_b.reply(Reply::Garbage);
        fleet.log.delivered("b", &t).await;
        b.wait_idle().await;
        assert_eq!(
            (fleet.db.attempts(&t).await, fleet.log.finished(&t)),
            (1, vec![("b", TaskState::Failed)]),
            "(attempts, finished webhooks)"
        );
        assert!(lc.ready_strict());
    })
    .await;
}

/// Not ignored: a graceful stop hands its tasks back, a task submitted while
/// it drained included, for another instance to take at once, counting no
/// attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_graceful_stop_hands_its_tasks_back() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{NSFW}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        let a = fleet.start("a", &toml).await;
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let download_a = origin.next("a downloads the input").await;
        // A drains before it stops: what it is sent meanwhile still runs.
        assert!(a.engine.lifecycle().drain());
        let late = a
            .submit(Submission::image_at(&origin.url("/late.png")))
            .await
            .id;
        let download_late = origin
            .next("a downloads the input sent while draining")
            .await;

        assert!(a.on(|e| async move { e.hand_back().await }).await);
        assert_eq!(
            fleet
                .log
                .count(|who, c| who == "a" && *c == Call::Release(2)),
            1
        );
        let download_b = origin.next("b takes a handed-back task").await;
        let download_b2 = origin.next("b takes the other").await;
        // A's runs stopped: what they fetched now changes nothing.
        download_a.reply(Reply::Garbage);
        download_late.reply(Reply::Garbage);
        download_b.reply(Reply::Garbage);
        download_b2.reply(Reply::Garbage);
        for id in [&t, &late] {
            fleet.log.delivered("b", id).await;
        }
        b.wait_idle().await;

        for id in [&t, &late] {
            assert_eq!(
                (fleet.db.attempts(id).await, fleet.log.finished(id)),
                (0, vec![("b", TaskState::Failed)]),
                "(attempts, finished webhooks) of {id}"
            );
        }
        assert_eq!(
            fleet
                .log
                .count(|who, c| who == "a" && matches!(c, Call::SetItemState(_, _, _, true))),
            2,
            "A wrote only its items' starts"
        );
    })
    .await;
}
