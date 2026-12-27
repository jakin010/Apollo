//! Startup recovery and task ownership: an instance's start leaves the tasks
//! other instances run alone, and the instance that starts after a crash
//! resumes what it left.

use apollo_domain::TaskState;

use super::{LEASE, Origin, Reply, SHORT_LEASE, fleet_test, shared_fleet_test};
use crate::testing::config::CLASSIFY;
use crate::testing::ppm;

/// Instances that start while another runs a task (a scale-out, say) look
/// for tasks to take over for a few leases: they leave it, and its attempts,
/// alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instances_starting_while_another_runs_a_task_leave_it_and_its_attempts_alone() {
    shared_fleet_test(async |fleet| {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let a = fleet.start("a", &toml).await;
        a.recover().await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let download_a = origin.next("a downloads the input").await;

        let mut peers = Vec::new();
        let mut resumed = Vec::new();
        for who in ["b1", "b2", "b3"] {
            let peer = fleet.start(who, &toml).await;
            resumed.push(peer.recover().await);
            peers.push(peer);
        }
        let late = origin.next_within(3 * LEASE).await;
        let during = fleet.task(&id).await;
        assert!(late.is_none(), "another instance downloaded A's input");

        download_a.reply(Reply::Body(ppm(8, 8, 1)));
        let task = fleet.finished(&id).await;
        a.idle().await;
        for peer in &peers {
            peer.idle().await;
        }

        assert_eq!(resumed, [0, 0, 0], "tasks each peer resumed at its start");
        assert_eq!(
            (during.state, during.attempts),
            (TaskState::Processing, 0),
            "while A ran it"
        );
        assert_eq!((task.state, task.attempts), (TaskState::Completed, 0));
        for peer in &peers {
            assert_eq!(fleet.log.changes(peer.who, &id), 0, "{} wrote it", peer.who);
        }
        assert_eq!(fleet.log.finished(&id), [("a", TaskState::Completed)]);
    })
    .await;
}

/// The instance that starts after a crash takes the task the crash left:
/// at its start on SQLite (one process owns the file), once the clean-up freed
/// the lapsed claim on a shared database. The crash counts one attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_started_after_a_crash_resumes_its_task_counting_one_attempt() {
    fleet_test(async |fleet| {
        let origin = Origin::start();
        let backend = fleet.backend;
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let a = fleet.start("a", &toml).await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let _download = origin.next("a downloads the input").await;
        a.crash();

        let b = fleet.start("b", &toml).await;
        let resumed = b.recover().await;
        origin
            .next("b downloads the input")
            .await
            .reply(Reply::Body(ppm(8, 8, 1)));
        let task = fleet.finished(&id).await;
        b.idle().await;

        let shared = fleet.store.several_mains();
        assert_eq!(
            resumed,
            usize::from(!shared),
            "{backend}: tasks B resumed at its start"
        );
        assert_eq!(
            (task.state, task.attempts),
            (TaskState::Completed, 1),
            "{backend}: {task:?}"
        );
        assert_eq!(
            fleet.log.finished(&id),
            [("b", TaskState::Completed)],
            "{backend}"
        );
    })
    .await;
}
