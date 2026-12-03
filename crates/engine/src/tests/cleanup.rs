use std::path::PathBuf;
use std::time::Duration;

use apollo_domain::{ErrorKind, ItemState, ModelState, TaskState};

use crate::testing::{Fixture, NSFW, crashed_claim, task};

#[tokio::test]
async fn poison_task_is_failed_reported_and_cleaned_up() {
    let f = Fixture::new().await;
    let upload = f.engine.staged_upload("poison.bin");
    f.storage
        .create_task(
            &task(
                "t",
                TaskState::Processing,
                ItemState::Processing,
                Some(upload.clone()),
            ),
            Some(&crashed_claim()),
            None,
        )
        .await
        .unwrap();
    // Three crashes already happened; this recovery is the fourth attempt.
    for _ in 0..3 {
        f.storage.increment_attempts("t").await.unwrap();
    }

    assert_eq!(f.engine.recover().await.unwrap(), 0);

    let t = f.storage.get_task("t").await.unwrap().unwrap();
    assert_eq!(t.state, TaskState::Failed);
    assert_eq!(t.items[0].state, ItemState::Failed);
    assert_eq!(t.items[0].error.as_ref().unwrap().kind, ErrorKind::Internal);
    assert_eq!(t.items[0].results["m"].state, ModelState::Failed);
    assert!(!upload.exists(), "poison task's upload should be removed");
}

#[tokio::test]
async fn upload_dir_is_private() {
    let f = Fixture::new().await;
    let dir = f.engine.ensure_upload_dir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
    assert!(dir.ends_with("uploads"));
}

#[tokio::test]
async fn only_files_directly_in_the_upload_dir_are_read_or_removed() {
    let f = Fixture::with_config(NSFW).await;
    let dir = f.engine.ensure_upload_dir().unwrap();
    for (path, staged) in [
        (dir.join("a.bin"), true),
        (dir.join("sub").join("a.bin"), false),
        (dir.join("..").join("a.bin"), false),
        (dir.clone(), false),
        (PathBuf::from("/etc/hosts"), false),
    ] {
        assert_eq!(f.engine.is_staged_upload(&path), staged, "{path:?}");
    }

    // A task row pointing elsewhere: the file is neither read nor removed.
    let elsewhere = tempfile::tempdir().unwrap();
    let file = elsewhere.path().join("private.png");
    std::fs::write(&file, b"keep me").unwrap();
    let mut row = task(
        "t",
        TaskState::Queued,
        ItemState::Queued,
        Some(file.clone()),
    );
    row.items[0].models = vec!["nsfw".into()];
    f.storage.create_task(&row, None, None).await.unwrap();
    assert_eq!(f.engine.recover().await.unwrap(), 1);
    f.engine.in_flight_drops_to_zero().await;
    let stored = f.storage.get_task("t").await.unwrap().unwrap();
    let error = stored.items[0].error.clone().unwrap();
    assert_eq!(error.kind, ErrorKind::Fetch, "{error:?}");
    assert!(error.message.contains("not an upload"), "{error:?}");
    assert_eq!(std::fs::read(&file).unwrap(), b"keep me");
}

#[tokio::test]
async fn the_hourly_sweep_removes_only_old_uploads_of_this_process_tasks() {
    let f = Fixture::new().await;
    let staged = |name: &str, age_secs: u64| {
        let path = f.engine.staged_upload(name);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(age_secs))
            .unwrap();
        path
    };
    let deleted = staged("deleted.bin", 7200);
    let fresh = staged("fresh.bin", 60);
    let queued = staged("queued.bin", 7200);
    // A file no task here reads: perhaps of a server with another database.
    let other = staged("other.bin", 7200);
    for (id, path) in [
        ("deleted", &deleted),
        ("fresh", &fresh),
        ("queued", &queued),
    ] {
        let t = task(id, TaskState::Queued, ItemState::Queued, Some(path.clone()));
        f.storage.create_task(&t, None, None).await.unwrap();
        f.engine.note_uploads(&t);
    }
    // Deleted through another instance, while not running here.
    for id in ["deleted", "fresh"] {
        f.storage.delete_task(id).await.unwrap().unwrap();
    }
    f.engine.sweep_own_uploads().await;
    assert!(!deleted.exists(), "the deleted task's upload is removed");
    assert!(fresh.exists(), "a young file stays");
    assert!(queued.exists(), "a queued task keeps its upload");
    assert!(other.exists(), "another server's file is left alone");
    let known = || f.engine.inner.uploads.lock().unwrap().len();
    assert_eq!(known(), 2);
    // A file that went some other way is forgotten.
    std::fs::remove_file(&fresh).unwrap();
    f.engine.sweep_own_uploads().await;
    assert_eq!(known(), 1);
}
