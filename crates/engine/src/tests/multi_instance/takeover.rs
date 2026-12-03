//! Leases that lapse: which task another instance takes over, and a run that
//! can't renew its lease stops before that and hands it back.

use std::time::{Duration, Instant};

use apollo_domain::{ErrorKind, Item, ItemState, Task, TaskState};

use super::{Call, LEASE, Origin, Reply, SHORT_LEASE, fleet_test};
use crate::testing::{NSFW, WAIT, crashed_claim, wait_within};
use crate::{Run, Submission};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_takes_over_a_dead_instances_task() {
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
        let _download = origin.next("a downloads the input").await;
        // While A runs it, renewing its lease, B leaves it alone.
        let early = origin.next_within(3 * LEASE).await;
        assert!(early.is_none(), "B took over a task A was still running");

        a.crash();
        let crashed = Instant::now();
        let taken = origin.next_within(WAIT).await;
        let took = crashed.elapsed();
        let state = fleet.task(&t).await.state;
        if let Some(download) = taken {
            download.reply(Reply::Garbage);
        }
        b.wait_idle().await;
        fleet.log.settled("b", &t).await;

        let claimed = fleet
            .log
            .count(|who, c| who == "b" && matches!(c, Call::Claim(id, Some(1)) if *id == t));
        assert!(
            claimed == 1 && fleet.task(&t).await.state.is_terminal(),
            "B never took over the task of the instance that died: after {took:?} \
             it is {state:?}, B's claims {claimed}"
        );
        // Within its lease, a renewal period and a pass after the crash.
        assert!(took < 3 * LEASE, "took {took:?}");
        assert_eq!(fleet.db.attempts(&t).await, 1, "a crash counts one attempt");
    })
    .await;
}

/// Not ignored: a takeover takes only as much as there is room for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_takeover_stops_at_the_room_left() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let b = fleet
            .start("b", &format!("[app]\nmax_pending = 2\n{SHORT_LEASE}{NSFW}"))
            .await;
        // Three tasks nobody holds.
        let mut ids = Vec::new();
        for path in ["/1.png", "/2.png", "/3.png"] {
            let task = fleet.unclaimed(&origin.url(path)).await;
            ids.push(task.id);
        }

        let resumed = b.recover().await;
        let mut downloads = Vec::new();
        for _ in 0..resumed {
            downloads.push(origin.next("b downloads a task it took").await);
        }
        let mut left = 0;
        for id in &ids {
            if fleet.db.lease(id).await.0.is_none() {
                left += 1;
            }
        }
        for download in downloads {
            download.reply(Reply::Garbage);
        }
        b.wait_idle().await;

        assert_eq!(
            (resumed, left),
            (2, 1),
            "(tasks B took, tasks left unclaimed)"
        );
    })
    .await;
}

/// Not ignored: the poison guard leaves a task cancelled meanwhile cancelled,
/// with its items finished as cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_cancelled_while_failed_as_poison_ends_cancelled() {
    fleet_test(|fleet| async move {
        let a = fleet.start("a", NSFW).await;
        let b = fleet.start("b", &format!("{SHORT_LEASE}{NSFW}")).await;
        // A task that has used up its resume attempts; its last runner
        // crashed (its claim was never handed back), and its lease lapsed.
        let mut task = Task::new(
            uuid::Uuid::new_v4().to_string(),
            vec![apollo_domain::Item::new(
                Submission::local_file().input,
                vec!["nsfw".into()],
                None,
            )],
            None,
        );
        task.state = TaskState::Processing;
        fleet
            .store
            .create_task(&task, Some(&crashed_claim()), None)
            .await
            .unwrap();
        for _ in 0..3 {
            fleet.store.increment_attempts(&task.id).await.unwrap();
        }
        fleet.db.expire_lease(&task.id, LEASE).await;

        // B takes it over once it's been connected for a whole lease (its
        // start takes only unclaimed tasks); it's cancelled (through A) just
        // as B claims it.
        let hold = b.hold_storage(1, |c| matches!(c, Call::Claim(..)));
        // Its start, or its takeover loop, claims it: either way it ends as
        // poison, not resumed.
        let starting = b.spawn(|e| async move { e.recover().await.unwrap() });
        hold.entered("b claims the task").await;
        a.cancel(&task.id).await;
        hold.release();
        assert_eq!(starting.await.unwrap(), 0);
        fleet
            .log
            .wait_for("b fails it as poison", |who, c| {
                who == "b" && matches!(c, Call::Claim(id, Some(4)) if *id == task.id)
            })
            .await;
        b.wait_idle().await;
        fleet.log.settled("b", &task.id).await;

        let end = fleet.task(&task.id).await;
        assert_eq!(
            (end.state, end.items[0].state),
            (TaskState::Cancelled, ItemState::Cancelled)
        );
        assert_eq!(fleet.log.finished(&task.id), [("b", TaskState::Cancelled)]);
    })
    .await;
}

/// Not ignored: a task cancelled while its runner was dead gets its items
/// finished, as cancelled, by whoever takes its lapsed lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_task_whose_runner_died_is_finished() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{NSFW}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        // A's lease is the default one, so it can't lapse before the test says.
        let a = fleet.start("a", NSFW).await;
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let _download = origin.next("a downloads the input").await;
        a.crash();

        // Cancelled through B, which doesn't run it: its item is left running.
        b.cancel(&t).await;
        let cancelled = fleet.task(&t).await;
        assert_eq!(
            (cancelled.state, cancelled.items[0].state),
            (TaskState::Cancelled, ItemState::Processing)
        );
        fleet.db.expire_lease(&t, LEASE).await;
        fleet.log.delivered("b", &t).await;
        b.wait_idle().await;
        let end = fleet.task(&t).await;

        assert_eq!(
            (end.items[0].state, fleet.log.finished(&t), origin.hits()),
            (ItemState::Cancelled, vec![("b", TaskState::Cancelled)], 1),
            "(item, finished webhooks, downloads)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_without_the_model_fails_a_task_it_takes_over() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        // B has no `special` model.
        let b = fleet.start("b", &format!("{SHORT_LEASE}{NSFW}")).await;
        b.recover().await;
        let special = "[models.special]\narchitecture = \"vit\"\nrepo = \"test/special\"\n";
        let a = fleet
            .start("a", &format!("{SHORT_LEASE}{NSFW}{special}"))
            .await;
        let t = a
            .submit(Submission {
                run: Run::Models(vec!["special".into()]),
                ..Submission::image_at(&origin.url("/t.ppm"))
            })
            .await
            .id;
        let c = a
            .submit(Submission::image_at(&origin.url("/c.ppm")))
            .await
            .id;
        let _downloads = [
            origin.next("a downloads an input").await,
            origin.next("a downloads an input").await,
        ];
        a.crash();
        // Both leases lapsed.
        fleet.db.expire_lease(&t, LEASE).await;
        fleet.db.expire_lease(&c, LEASE).await;

        // B takes over the task it can run...
        let download = origin.next("b takes the nsfw task over").await;
        assert_eq!(download.path, "/c.ppm");
        download.reply(Reply::Garbage);
        b.wait_idle().await;
        fleet.log.settled("b", &c).await;
        // ...and, a few passes on, has left the other alone.
        tokio::time::sleep(LEASE).await;
        let task = fleet.task(&t).await;
        let claims = fleet.log.claims("b", &t);

        assert!(
            !task.state.is_terminal() && claims == 0 && origin.hits() == 3,
            "B took over a task for a model it doesn't have: {:?}, B's claims {claims}",
            task.items[0].results.get("special")
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_no_instance_can_run_is_failed_once_stale() {
    fleet_test(|fleet| async move {
        let b = fleet.start("b", &format!("{SHORT_LEASE}{NSFW}")).await;
        // A task for a model B doesn't have, whose runner stopped long ago
        // (past the grace): nobody that looked could run it.
        let task = Task::new(
            uuid::Uuid::new_v4().to_string(),
            vec![Item::new(
                Submission::local_file().input,
                vec!["gone".into()],
                None,
            )],
            None,
        );
        fleet
            .store
            .create_task(&task, Some(&crashed_claim()), None)
            .await
            .unwrap();
        fleet.db.expire_lease(&task.id, 20 * LEASE).await;

        b.recover().await;
        fleet.log.delivered("b", &task.id).await;
        b.wait_idle().await;
        let end = fleet.task(&task.id).await;
        let error = end.items[0].error.clone().unwrap();

        assert_eq!(
            (end.state, error.kind),
            (TaskState::Failed, ErrorKind::ModelUnavailable),
            "{}",
            error.message
        );
        assert!(error.message.contains("gone"), "{}", error.message);
    })
    .await;
}

/// Not ignored: a runner cut off from the database (its renewals and its
/// hand-back hang) stops before its lease lapses, and writes nothing more; the
/// instance that takes the task over then runs it, counting one attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runner_whose_lease_was_taken_over_stops() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{NSFW}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        let a = fleet.start("a", &toml).await;
        let cut = a.hold_storage(usize::MAX, Call::is_renewal_or_hand_back);
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let download_a = origin.next("a downloads the input").await;
        cut.entered("a renews its lease").await;

        // A stops within its lease, before B may take the task over.
        let stopped = wait_within(LEASE, || a.run_stopped(&t)).await;
        let b_claimed = fleet.log.claims("b", &t);
        assert!(
            stopped && b_claimed == 0,
            "A stopped within its lease: {stopped}, B had claimed it {b_claimed} times"
        );

        // A's hand-back hangs too, so B takes the lapsed lease over, counting
        // an attempt.
        let download_b = origin.next("b takes the lapsed task over").await;
        let claim_b = fleet
            .log
            .lock()
            .iter()
            .position(|(who, c)| *who == "b" && *c == Call::Claim(t.clone(), Some(1)))
            .expect("B's claim, counting an attempt");
        // A's download ends: A writes nothing for it.
        download_a.reply(Reply::Garbage);
        a.wait_idle().await;
        // A's hand-back goes through now, and finds the task taken.
        cut.open();
        fleet
            .log
            .wait_for("a hands its claim back", |who, c| {
                who == "a" && *c == Call::Release(0)
            })
            .await;
        download_b.reply(Reply::Garbage);
        fleet.log.delivered("b", &t).await;
        b.wait_idle().await;

        assert_eq!(fleet.log.finished(&t), [("b", TaskState::Failed)]);
        assert_eq!(fleet.db.attempts(&t).await, 1);
        let after: Vec<Call> = fleet.log.lock()[claim_b..]
            .iter()
            .filter(|(who, _)| *who == "a")
            .map(|(_, c)| c.clone())
            .collect();
        assert_eq!(after, [Call::Release(0)], "A's calls after B's claim");
    })
    .await;
}

/// Not ignored: a database outage for every instance, longer than the lease,
/// stops the running task; once the database is back its runner hands it back,
/// and it runs again with no attempt counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_outage_for_everyone_hands_runs_back_uncounted() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{NSFW}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        let a = fleet.start("a", &toml).await;
        a.recover().await;
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let download_a = origin.next("a downloads the input").await;
        // B may take lapsed leases over: only its takeover read, timing out,
        // keeps it from taking A's task once the database is back.
        assert!(
            wait_within(2 * LEASE, || b.engine.settled()).await,
            "B settled"
        );

        // Every lease call of both hangs.
        let hold_a = a.hold_storage(usize::MAX, Call::is_lease_call);
        let hold_b = b.hold_storage(usize::MAX, Call::is_lease_call);
        assert!(
            wait_within(LEASE, || a.run_stopped(&t)).await,
            "A stopped within its lease"
        );
        download_a.reply(Reply::Garbage);
        a.wait_idle().await;
        // The outage outlasts the lease on the database's clock.
        tokio::time::sleep(2 * LEASE).await;
        let during = fleet.task(&t).await;
        assert_eq!(
            during.items[0].state,
            ItemState::Processing,
            "A wrote nothing after it stopped"
        );

        // The database answers B half a lease before A. B's reads timed out, so
        // it isn't settled, and it leaves A's lapsed lease alone until A's
        // hand-back lands.
        hold_b.open();
        tokio::time::sleep(LEASE / 2).await;
        hold_a.open();
        let download = origin.next("the task runs again").await;
        download.reply(Reply::Garbage);
        fleet
            .log
            .wait_for(
                "the finished webhook is delivered",
                |_, c| matches!(c, Call::WebhookDelivered(id, _) if *id == t),
            )
            .await;
        a.wait_idle().await;
        b.wait_idle().await;

        // Only a hand-back clears a claim, and a claim that replaces one never
        // handed back counts an attempt: no attempt means A's hand-back landed
        // before anyone claimed the task again.
        assert_eq!(
            (fleet.db.attempts(&t).await, fleet.log.finished(&t).len()),
            (0, 1),
            "(attempts, finished webhooks)"
        );
        // That hand-back is logged as Release(1), unless its wait (a renewal
        // period) ran out while the database was applying it: then the next
        // tick's hand-back finds nothing left and is logged as Release(0).
        assert!(
            fleet
                .log
                .count(|who, c| who == "a" && matches!(c, Call::Release(_)))
                >= 1,
            "A handed its claim back"
        );
    })
    .await;
}

/// Not ignored: a look for tasks to take over that hangs for less than a lease
/// and then finds a lease lapsed (the database was out of reach for everyone)
/// looks again half a lease later instead of taking it: by then the lease's
/// holder has handed it back, and it runs again uncounted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_look_for_lapsed_leases_takes_none() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{NSFW}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        let a = fleet.start("a", &toml).await;
        a.recover().await;
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let download_a = origin.next("a downloads the input").await;
        assert!(
            wait_within(2 * LEASE, || b.engine.settled()).await,
            "B settled"
        );

        // The database is out of reach: A stops, and B's next look hangs.
        let hold_a = a.hold_storage(usize::MAX, Call::is_lease_call);
        let read_b = b.hold_storage(1, |c| matches!(c, Call::Claimable));
        read_b.entered("b looks for tasks to take over").await;
        let hung = Instant::now();
        assert!(
            wait_within(LEASE, || a.run_stopped(&t)).await,
            "A stopped within its lease"
        );
        download_a.reply(Reply::Garbage);
        a.wait_idle().await;
        // A's lease lapses on the database's clock.
        let deadline = Instant::now() + 2 * LEASE;
        while fleet.db.lease(&t).await.1 {
            assert!(Instant::now() < deadline, "A's lease never lapsed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if let Some(rest) = (LEASE / 2).checked_sub(hung.elapsed()) {
            tokio::time::sleep(rest).await;
        }

        // The database is back for both: B's look answers, with A's lapsed
        // lease; A hands its task back.
        read_b.release();
        hold_a.open();
        tokio::time::sleep(LEASE / 4).await;
        let taken = fleet.log.claims("b", &t);

        let download = origin.next("the task runs again").await;
        download.reply(Reply::Garbage);
        fleet
            .log
            .wait_for(
                "the finished webhook is delivered",
                |_, c| matches!(c, Call::WebhookDelivered(id, _) if *id == t),
            )
            .await;
        a.wait_idle().await;
        b.wait_idle().await;
        assert_eq!(
            (taken, fleet.db.attempts(&t).await),
            (0, 0),
            "(B's claims right after its slow look, attempts)"
        );
    })
    .await;
}

/// Not ignored: renewals a stopped run sent, applied late (the database
/// client queued them), and its hand-back, in whatever order they land, count
/// no attempt: the task runs again once, as if handed back at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renewal_applied_after_the_stop_changes_nothing() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let a = fleet.start("a", &format!("{SHORT_LEASE}{NSFW}")).await;
        a.recover().await;
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let download_a = origin.next("a downloads the input").await;

        // A's renewals and hand-backs are queued, not lost; and its takeover
        // can't run the task again until the test says.
        let queued = a.hold_storage_detached(usize::MAX, Call::is_renewal_or_hand_back);
        let reads = a.hold_storage(usize::MAX, |c| matches!(c, Call::Claimable));
        assert!(
            wait_within(LEASE, || a.run_stopped(&t)).await,
            "A stopped within its lease"
        );
        download_a.reply(Reply::Garbage);
        a.wait_idle().await;
        // The queued calls land after the lease lapsed.
        tokio::time::sleep(2 * LEASE).await;
        queued.open();
        fleet
            .log
            .wait_for("a hands its claim back", |who, c| {
                who == "a" && *c == Call::Release(1)
            })
            .await;
        reads.open();
        let download = origin.next("the task runs again").await;
        download.reply(Reply::Garbage);
        fleet.log.delivered("a", &t).await;
        a.wait_idle().await;

        assert_eq!(
            (
                fleet.db.attempts(&t).await,
                fleet
                    .log
                    .count(|who, c| who == "a" && *c == Call::Release(1)),
                fleet.log.finished(&t),
            ),
            (0, 1, vec![("a", TaskState::Failed)]),
            "(attempts, A's hand-backs, finished webhooks)"
        );
    })
    .await;
}
