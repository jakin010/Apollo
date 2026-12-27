//! Cleanup on the engine handle: a task that crashed too often, the upload
//! folder, and inputs outside it.

use std::path::PathBuf;
use std::sync::Arc;

use apollo_config::Config;
use apollo_domain::task::{RunProfile, Task, TaskKind, TaskState};
use apollo_domain::{ErrorKind, Input, MediaKind};
use apollo_storage::store::Storage;
use apollo_storage::testing::PlantedLease;
use apollo_storage::testing::StorageTestExt;

use crate::lifecycle::Engine;
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::store::Scratch;

/// The handle over [`CLASSIFY`] on `scratch`'s database, its folders those
/// of `folders`.
fn handle(folders: &TinyFolders, scratch: &Scratch) -> Engine {
    let mut config: Config = config_in(folders.dir(), folders.models(), CLASSIFY);
    config.database = scratch.database();
    Engine::new(Arc::new(config), scratch.store(), None).unwrap()
}

/// Stores the plan `classify` of `engine` as a revision, and the task `id`
/// running it over the image at `path`, claimed with `lease` when given.
async fn plant(
    engine: &Engine, store: &dyn Storage, id: &str, path: PathBuf, lease: Option<&PlantedLease<'_>>,
) {
    let plan = engine.live().catalog.plan("classify").unwrap().unwrap();
    let bytes = serde_json::to_vec(&plan).unwrap();
    let revision = blake3::hash(&bytes).to_hex().to_string();
    store.put_revision(&revision, &bytes).await.unwrap();
    let task = Task::new(id, TaskKind::Classify, revision, RunProfile::Normal, None);
    let input = Input::Bytes {
        path,
        kind: MediaKind::Image,
    };
    store.create_plain(&task, input, lease).await;
}

#[tokio::test]
async fn the_upload_folder_is_owner_only_and_named_uploads() {
    let scratch = Scratch::sqlite().await;
    let (_, folders) = TinyLive::new("").into_shared();
    let engine = handle(&folders, &scratch);
    let staged = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, 1))
        .await
        .unwrap();
    let dir = engine.upload_dir();
    assert!(staged.path().starts_with(&dir));
    assert!(dir.ends_with("uploads"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_whose_input_is_outside_the_upload_folder_fails_to_fetch_and_keeps_the_file() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (_, folders) = TinyLive::new("").into_shared();
        let engine = handle(&folders, scratch);
        let elsewhere = tempfile::tempdir().unwrap();
        let file = elsewhere.path().join("private.ppm");
        std::fs::write(&file, ppm(8, 8, 1)).unwrap();
        let store = scratch.store();
        plant(&engine, store.as_ref(), "outside", file.clone(), None).await;

        assert_eq!(engine.recover().await.unwrap(), 0, "{name}");

        let inspect = engine.inspect();
        let task = inspect.finished("outside").await;
        assert_eq!(task.state, TaskState::Failed, "{name}");
        let error = task.error.expect("the task's error");
        assert_eq!(error.kind, ErrorKind::Fetch, "{error:?}");
        assert!(
            error
                .message
                .contains("is not an upload this server staged"),
            "{error:?}"
        );
        inspect.idle().await;
        engine.delete_task("outside").await.unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), ppm(8, 8, 1), "{name}");
    })
    .await;
}
