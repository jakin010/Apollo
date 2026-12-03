//! Startup recovery and task ownership: an instance's start leaves the tasks
//! other instances run alone.

use apollo_domain::TaskState;

use super::{LEASE, Origin, Reply, SHORT_LEASE, fleet_test};
use crate::Submission;
use crate::testing::NSFW;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_starting_instance_reruns_a_task_another_is_running() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{NSFW}");
        let a = fleet.start("a", &toml).await;
        let b = fleet.start("b", &toml).await;
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let download_a = origin.next("a downloads the input").await;

        // B starts while A is downloading, then looks for tasks to take over
        // for a few leases, settled from the first one on: A's renewals keep
        // the task A's.
        let resumed = b.recover().await;
        let late = origin.next_within(3 * LEASE).await;
        let (holder, live) = fleet.db.lease(&t).await;

        download_a.reply(Reply::Garbage);
        fleet.log.delivered("a", &t).await;
        if let Some(download) = late {
            download.reply(Reply::Garbage);
        }
        b.wait_idle().await;
        fleet.log.settled("b", &t).await;

        assert!(
            holder.as_deref().is_some_and(|h| h.starts_with("a/")) && live,
            "A held a live lease: {holder:?}, live {live}"
        );
        assert_eq!(
            (resumed, origin.hits(), fleet.log.finished(&t).len()),
            (0, 1, 1),
            "B took over the task A was running: \
             (tasks B resumed at its start, downloads, finished webhooks)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starting_instances_use_up_a_healthy_tasks_attempts() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{NSFW}");
        let a = fleet.start("a", &toml).await;
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let mut downloads = vec![origin.next("a downloads the input").await];

        // Four more instances start (a scale-out, say) while A runs the task,
        // and look for tasks to take over for a few leases: no crash anywhere.
        let mut peers = Vec::new();
        let mut resumed = Vec::new();
        for who in ["b1", "b2", "b3", "b4"] {
            let peer = fleet.start(who, &toml).await;
            resumed.push(peer.recover().await);
            peers.push(peer);
        }
        while let Some(download) = origin.next_within(3 * LEASE).await {
            downloads.push(download);
        }
        let after = fleet.task(&t).await;
        let attempts = fleet.db.attempts(&t).await;

        for download in downloads {
            download.reply(Reply::Garbage);
        }
        a.wait_idle().await;
        for peer in &peers {
            peer.wait_idle().await;
        }

        assert_eq!(
            (resumed, attempts, after.state, origin.hits()),
            (vec![0, 0, 0, 0], 0, TaskState::Processing, 1),
            "instances starting up spent the attempts of a task A was running \
             fine: (tasks each resumed, attempts, state, downloads); item error {:?}",
            after.items[0].error
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_starting_instance_counts_others_work_as_its_own() {
    let toml = format!("[app]\nmax_pending = 2\n{SHORT_LEASE}{NSFW}");
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let a = fleet.start("a", &toml).await;
        let b = fleet.start("b", &toml).await;
        let mut downloads = Vec::new();
        for path in ["/1.png", "/2.png"] {
            a.submit(Submission::image_at(&origin.url(path))).await;
            downloads.push(origin.next("a downloads an input").await);
        }
        // And one task nobody holds (stored before leases existed): B may
        // take that one.
        fleet.unclaimed(&origin.url("/3.png")).await;

        // B starts with no work of its own.
        let resumed = b.recover().await;
        for _ in 0..resumed {
            downloads.push(origin.next("b downloads a resumed input").await);
        }
        let held = b.in_flight();
        let room = b
            .on(|e| async move {
                let probe = Submission::local_file();
                e.check_submission(&probe.input, &probe.run)
                    .map_err(|e| e.to_string())
            })
            .await;

        for download in downloads {
            download.reply(Reply::Garbage);
        }
        a.wait_idle().await;
        b.wait_idle().await;

        assert_eq!(
            (resumed, held, room.clone()),
            (1, 1, Ok(())),
            "B counts A's tasks as its own: (tasks B took, its items in flight, room)"
        );
    })
    .await;
}
