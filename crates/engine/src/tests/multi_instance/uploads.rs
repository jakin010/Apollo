//! Uploads, which sit on one server's disk while their tasks are in the
//! shared database: a task is pinned to the node its upload is on, only that
//! node reads it, a dead node's upload fails elsewhere once its grace has
//! passed, and no node reads or removes other files.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use apollo_domain::TaskState;
use apollo_domain::task::{ErrorKind, Input, MediaKind, RunProfile, Task, TaskKind};
use apollo_storage::dto::TaskInput;

use super::{Call, LEASE, Origin, Reply, SHORT_LEASE, fleet_test, shared_fleet_test, wait_until};
use crate::testing::config::CLASSIFY;
use crate::testing::ppm;

/// The files in `dir`.
fn files(dir: &Path) -> Vec<PathBuf> {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries.map(|entry| entry.unwrap().path()).collect(),
        Err(_) => Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_maintenance_pass_keeps_another_instances_upload_in_progress() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        // Both servers use one cache directory (shared storage for the model
        // weights, say).
        let shared = tempfile::tempdir().unwrap();
        let uploads = shared.path().join("uploads");
        let a = fleet.start_in("a", CLASSIFY, shared.path()).await;
        let b = fleet.start_in("b", CLASSIFY, shared.path()).await;
        // An orphan two hours old.
        std::fs::create_dir_all(&uploads).unwrap();
        let orphan = uploads.join("orphan.bin");
        std::fs::write(&orphan, b"orphan").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&orphan)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(7200))
            .unwrap();
        // An upload has arrived at A, whose task isn't stored yet.
        let create = a.hold_storage(1, |c| matches!(c, Call::CreateTask(_)));
        let submit = a.spawn(|f| async move {
            f.classify(
                apollo_domain::plan::PlanChoice::Named("classify".into()),
                apollo_domain::MediaKind::Image,
                ppm(8, 8, 1),
            )
            .await
            .unwrap()
        });
        create.entered("a stores the task").await;
        let staged: Vec<PathBuf> = files(&uploads)
            .into_iter()
            .filter(|path| *path != orphan)
            .collect();
        assert_eq!(staged.len(), 1, "{backend}: A's upload: {staged:?}");

        // B's first maintenance pass, as at its start.
        b.on(|f| async move { f.maintenance_pass(true).await })
            .await;
        let (kept, swept) = (staged[0].exists(), !orphan.exists());
        create.release();
        let id = submit.await.unwrap();
        let task = fleet.finished(&id).await;
        a.idle().await;
        b.idle().await;

        assert_eq!(
            (kept, swept, task.state),
            (true, true, TaskState::Completed),
            "{backend}: (A's upload kept, the old orphan swept, A's task read \
             its upload): {task:?}"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dead_instances_upload_is_left_within_its_grace_and_failed_after_it() {
    shared_fleet_test(async |fleet| {
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        // A dies with an upload task `t` and a plain one `c` (a URL input,
        // unpinned) unfinished.
        let a = fleet.start("a", &toml).await;
        let node = a.fixture.node().to_string();
        let start = a.hold_processing();
        let t = a.classify(ppm(8, 8, 1)).await;
        start.entered("a starts the upload task").await;
        let c = a.classify_url(&origin.url("/c.ppm")).await;
        let _download = origin.next("a downloads the plain task's input").await;
        a.crash();
        let crashed = Instant::now();

        // B takes the plain task over once A's lease lapsed...
        let download = origin.next("b takes the plain task over").await;
        assert_eq!(download.path, "/c.ppm");
        download.reply(Reply::Body(ppm(8, 8, 2)));
        assert_eq!(fleet.finished(&c).await.state, TaskState::Completed);
        // ...and, a lease on, has left the upload alone. A fixed wait, for
        // something that must not happen.
        tokio::time::sleep(LEASE).await;
        let task = fleet.task(&t).await;
        assert!(
            !task.state.is_terminal() && fleet.log.claims("b", &t) == 0,
            "B took over a task uploaded to A within its grace: {task:?}"
        );

        // Past the grace (ten leases), B fails it without reading it: no
        // sooner than nine leases after the crash, a lease of slack for when
        // A last renewed.
        let task = fleet.finished(&t).await;
        let failed_after = crashed.elapsed();
        assert!(
            failed_after >= 9 * LEASE,
            "B failed the upload task {failed_after:?} after A's crash, within its grace"
        );
        b.idle().await;
        let error = task.error.clone().expect("the task's error");
        assert_eq!(
            (task.state, error.kind, fleet.log.finished(&t)),
            (
                TaskState::Failed,
                ErrorKind::Fetch,
                vec![("b", TaskState::Failed)]
            ),
            "{error:?}"
        );
        assert!(
            error
                .message
                .contains(&format!("was uploaded to node {node}")),
            "{}",
            error.message
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_upload_whose_node_died_is_finished_as_cancelled() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let a = fleet.start("a", &toml).await;
        let start = a.hold_processing();
        let t = a.classify(ppm(8, 8, 1)).await;
        start.entered("a starts the upload task").await;
        a.crash();

        // Cancelled through B, well within the upload's grace: finishing it
        // as cancelled reads no input, so B does it (at its start on SQLite,
        // once A's lease lapsed on a shared database).
        let b = fleet.start("b", &toml).await;
        b.cancel(&t).await;
        b.recover().await;
        let task = fleet.finished(&t).await;
        b.idle().await;

        assert_eq!(task.state, TaskState::Cancelled, "{backend}: {task:?}");
        assert_eq!(
            fleet.log.finished(&t),
            [("b", TaskState::Cancelled)],
            "{backend}: the task's FINISHED webhooks"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_row_cannot_name_a_file_outside_the_uploads() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let b = fleet.start("b", CLASSIFY).await;
        // The revision of `classify`, stored by a task B ran.
        let earlier = b.classify(ppm(8, 8, 1)).await;
        let revision = fleet.finished(&earlier).await.revision;
        b.idle().await;
        // An image, so a result for it would show B read it.
        let elsewhere = tempfile::tempdir().unwrap();
        let file = elsewhere.path().join("private.ppm");
        std::fs::write(&file, ppm(8, 8, 3)).unwrap();
        // Whoever can write to the shared database adds a task pointing there.
        let task = Task::new(
            uuid::Uuid::new_v4().to_string(),
            TaskKind::Classify,
            revision,
            RunProfile::Normal,
            None,
        );
        let input = TaskInput::new(Input::Bytes {
            path: file.clone(),
            kind: MediaKind::Image,
        });
        fleet
            .store
            .create_task(&task, &input, None, None)
            .await
            .unwrap();

        assert_eq!(b.recover().await, 1, "{backend}: B resumed the task");
        let finished = fleet.finished(&task.id).await;
        wait_until("b delivers the task's FINISHED webhook", async || {
            !fleet.log.finished(&task.id).is_empty()
        })
        .await;
        b.idle().await;
        let results = fleet.store.results(&task.id).await.unwrap();
        let read = results.iter().any(|(_, update)| update.value.is_some());
        let refused = finished
            .error
            .iter()
            .chain(
                results
                    .iter()
                    .filter_map(|(_, update)| update.error.as_ref()),
            )
            .any(|error| {
                error
                    .message
                    .contains("is not an upload this server staged")
            });

        assert_eq!(
            (file.exists(), read, refused),
            (true, false, true),
            "{backend}: B read a file outside its upload folder or removed it \
             (file kept, a value for it, refused): {finished:?}, {results:?}"
        );
    })
    .await;
}
