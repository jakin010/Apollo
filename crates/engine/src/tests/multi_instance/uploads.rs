//! Uploads, which sit on one server's disk while their tasks are in the shared
//! database: only their own node reads them, and no node touches other files.

use std::time::Duration;

use apollo_domain::{ErrorKind, Input, Item, ItemState, MediaKind, Task, TaskState};

use super::{
    Fleet, Instance, LEASE, Origin, Reply, SHORT_LEASE, fleet_test, hash_names, pdq_model,
    wait_until,
};
use crate::Submission;
use crate::testing::{NSFW, ppm};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_starting_instance_deletes_an_upload_in_progress() {
    fleet_test(|fleet| async move {
        // Both servers use one cache directory (e.g. shared storage for the
        // model weights).
        let shared = tempfile::tempdir().unwrap();
        let a = fleet.start_in("a", NSFW, shared.path()).await;
        // An upload is arriving at A when B starts; another, two hours old,
        // is an orphan.
        let path = a.stage(b"not an image");
        let orphan = a.stage(b"orphan");
        std::fs::File::options()
            .write(true)
            .open(&orphan)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(7200))
            .unwrap();
        let b = fleet.start_in("b", NSFW, shared.path()).await;
        b.recover().await;
        let (kept, swept) = (path.exists(), !orphan.exists());

        let t = a.submit(Submission::uploaded(&path)).await.id;
        a.wait_idle().await;
        fleet.log.delivered("a", &t).await;
        let error = fleet.task(&t).await.items[0].error.clone().unwrap();

        assert_eq!(
            (kept, swept, error.kind),
            (true, true, ErrorKind::Decode),
            "B's start deleted A's upload in progress: (kept, the old orphan \
             swept, A's item error kind); A's error: {}",
            error.message
        );
    })
    .await;
}

/// A dead instance A with an upload task `t` and a plain one `c` (an http
/// input, unpinned), both waiting for A's only slot when A crashed; B running.
async fn dead_with_an_upload(
    fleet: &Fleet, origin: &Origin,
) -> (Instance, String, String, Option<tempfile::TempDir>) {
    let toml = format!("{SHORT_LEASE}{NSFW}");
    let b = fleet.start("b", &toml).await;
    b.recover().await;
    let a = fleet
        .start("a", &format!("[app]\nmax_concurrent = 1\n{toml}"))
        .await;
    let slot = a.engine.inner.gate.clone().acquire(0).await;
    let t = a
        .submit(Submission::uploaded(&a.stage(b"not an image")))
        .await
        .id;
    let c = a
        .submit(Submission::image_at(&origin.url("/c.png")))
        .await
        .id;
    wait_until("a's items wait for a slot", || a.slots_waiting() == 2).await;
    let disk = a.crash();
    drop(slot);
    (b, t, c, disk)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_to_a_dead_instance_fails_elsewhere_at_once() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let (b, t, c, _disk) = dead_with_an_upload(&fleet, &origin).await;
        // Both leases lapsed, within the upload's grace.
        fleet.db.expire_lease(&t, LEASE).await;
        fleet.db.expire_lease(&c, LEASE).await;

        // B takes the plain task over...
        let download = origin.next("b takes the plain task over").await;
        assert_eq!(download.path, "/c.png");
        download.reply(Reply::Garbage);
        b.wait_idle().await;
        fleet.log.settled("b", &c).await;
        // ...and, a few passes on, has left the upload alone.
        tokio::time::sleep(LEASE).await;
        let task = fleet.task(&t).await;
        let claims = fleet.log.claims("b", &t);

        assert!(
            !task.state.is_terminal() && claims == 0,
            "B took over a task uploaded to A within its grace: {:?}, B's claims {claims}",
            task.items[0].error
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dead_instances_upload_fails_after_its_grace() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let (b, t, c, _disk) = dead_with_an_upload(&fleet, &origin).await;
        // A has been gone longer than the grace (ten leases).
        fleet.db.expire_lease(&t, 20 * LEASE).await;
        fleet.db.expire_lease(&c, LEASE).await;
        origin
            .next("b takes the plain task over")
            .await
            .reply(Reply::Garbage);
        fleet.log.delivered("b", &t).await;
        b.wait_idle().await;
        fleet.log.settled("b", &c).await;
        let task = fleet.task(&t).await;
        let error = task.items[0].error.clone().unwrap();

        assert_eq!(
            (task.state, error.kind, fleet.log.finished(&t)),
            (
                TaskState::Failed,
                ErrorKind::Fetch,
                vec![("b", TaskState::Failed)]
            )
        );
        assert!(
            error.message.contains("uploaded to node a"),
            "{}",
            error.message
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_upload_whose_node_died_is_finished_as_cancelled() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let (b, t, c, _disk) = dead_with_an_upload(&fleet, &origin).await;
        // Cancelled through B; A's lease lapses, well within the upload's
        // grace: finishing it as cancelled reads no input, so B does it.
        b.cancel(&t).await;
        fleet.db.expire_lease(&t, LEASE).await;
        fleet.log.delivered("b", &t).await;
        let task = fleet.task(&t).await;
        fleet.db.expire_lease(&c, LEASE).await;
        origin
            .next("b takes the plain task over")
            .await
            .reply(Reply::Garbage);
        b.wait_idle().await;
        fleet.log.settled("b", &c).await;

        assert_eq!(
            (task.state, task.items[0].state, fleet.log.finished(&t)),
            (
                TaskState::Cancelled,
                ItemState::Cancelled,
                vec![("b", TaskState::Cancelled)]
            )
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_takes_its_own_pinned_task_back_even_when_full() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let toml = format!("[app]\nmax_concurrent = 1\nmax_pending = 1\n{SHORT_LEASE}{NSFW}");
        let a = fleet.start("a", &toml).await;
        let slot = a.engine.inner.gate.clone().acquire(0).await;
        let t = a
            .submit(Submission::uploaded(&a.stage(b"not an image")))
            .await
            .id;
        wait_until("a's item waits for a slot", || a.slots_waiting() == 1).await;
        let disk = a.crash().unwrap();
        drop(slot);
        fleet.db.expire_lease(&t, LEASE).await;

        // A comes back (same node, same disk), and is full at once: no room
        // for new work, though a slot is free.
        let full = format!("[app]\nmax_concurrent = 2\nmax_pending = 1\n{SHORT_LEASE}{NSFW}");
        let back = fleet.start_in("a", &full, disk.path()).await;
        back.submit(Submission::image_at(&origin.url("/busy.png")))
            .await;
        let busy = origin.next("a downloads its new work").await;
        let room = back
            .on(|e| async move {
                let probe = Submission::local_file();
                e.check_submission(&probe.input, &probe.run).is_ok()
            })
            .await;
        assert!(!room, "full");
        back.recover().await;
        fleet.log.delivered("a", &t).await;
        let error = fleet.task(&t).await.items[0].error.clone().unwrap();
        busy.reply(Reply::Garbage);
        back.wait_idle().await;

        // It ran it: its upload was read (and isn't an image).
        assert_eq!(error.kind, ErrorKind::Decode, "{}", error.message);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_row_makes_an_instance_read_and_delete_any_file() {
    fleet_test(|fleet| async move {
        let lists = tempfile::tempdir().unwrap();
        let b = fleet
            .start("b", &pdq_model(lists.path(), "ab", 1, "known"))
            .await;
        // An image, so a result for it shows B read it.
        let elsewhere = tempfile::tempdir().unwrap();
        let file = elsewhere.path().join("private.ppm");
        std::fs::write(&file, ppm(32, 32, 3)).unwrap();
        // Whoever can write to the shared database adds a task pointing there.
        let task = Task::new(
            uuid::Uuid::new_v4().to_string(),
            vec![Item::new(
                Input::Bytes {
                    path: file.clone(),
                    kind: MediaKind::Image,
                },
                vec!["hash".into()],
                None,
            )],
            None,
        );
        fleet.store.create_task(&task, None, None).await.unwrap();

        assert_eq!(b.recover().await, 1);
        b.wait_idle().await;
        fleet.log.delivered("b", &task.id).await;
        let task = fleet.task(&task.id).await;

        assert_eq!(
            (file.exists(), hash_names(&task)),
            (true, None),
            "B read a file outside its upload directory, classified it and \
             deleted it: (file kept, B's result for it)"
        );
    })
    .await;
}
