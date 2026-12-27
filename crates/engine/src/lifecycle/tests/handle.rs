//! The handle's submission, reads, watch, webhooks, catalog, status and
//! uploads.

use std::collections::BTreeMap;
use std::time::Duration;

use apollo_domain::MediaKind;
use apollo_domain::TaskState;
use apollo_domain::model::{Architecture, DeviceSpec, ModelLabels};
use apollo_domain::task::StepState;
use apollo_inference::FileHashCache;
use apollo_storage::dto::TaskQuery;

use super::fixture::{Tiny, classify};
use crate::dto::EventKind;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::tasks::TaskView;
use crate::testing::config::{CLASSIFY, OCR};
use crate::testing::store::Scratch;

const WAIT: Duration = Duration::from_secs(60);

#[tokio::test(flavor = "multi_thread")]
async fn a_classify_through_the_handle_is_read_back_in_each_view() {
    let tiny = Tiny::new();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (engine, sink) = tiny.engine(scratch, CLASSIFY).await;
        let id = classify(&engine, "classify", &[("order", "42")]).await;

        let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        assert_eq!(task.metadata["order"], "42", "{name}");

        for view in [
            TaskView::Default,
            TaskView::Full,
            TaskView::CurrentThresholds,
        ] {
            let read = engine.get(&id, view).await.unwrap().unwrap();
            assert_eq!(read.task.state, TaskState::Completed, "{name} {view:?}");
            assert_eq!(read.task.results.len(), 1, "{name} {view:?}");
            assert_eq!(
                read.task.results[0].state,
                StepState::Done,
                "{name} {view:?}"
            );
            assert_eq!(
                read.input.is_some(),
                view == TaskView::Full,
                "{name} {view:?}"
            );
        }
        assert!(
            engine
                .get("nope", TaskView::Default)
                .await
                .unwrap()
                .is_none()
        );

        let query = TaskQuery {
            owner: None,
            states: Vec::new(),
            created_after: None,
            created_before: None,
            limit: 10,
            after: None,
        };
        let page = engine.list_tasks(&query).await.unwrap();
        assert_eq!(page.tasks.len(), 1, "{name}");
        assert_eq!(page.tasks[0].id, id, "{name}");

        // The FINISHED event goes out from the outbox, with the task's
        // metadata.
        let inspect = engine.inspect();
        inspect.idle().await;
        let finished: Vec<_> = sink
            .events()
            .into_iter()
            .filter(|event| event.kind == EventKind::Finished)
            .collect();
        assert_eq!(finished.len(), 1, "{name}");
        assert_eq!(finished[0].task.id, id, "{name}");
        assert_eq!(finished[0].task.state, TaskState::Completed, "{name}");
        assert_eq!(
            finished[0].task.metadata,
            BTreeMap::from([("order".to_string(), "42".to_string())]),
            "{name}"
        );
        assert_eq!(inspect.results(&id).await.len(), 1, "{name}");
        inspect.in_flight_drops_to_zero().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_store_bumps_the_watches_on_each_write() {
    let tiny = Tiny::new();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (engine, _sink) = tiny.engine(scratch, CLASSIFY).await;
        let mut bumps = engine.inner.bumps.subscribe();
        let id = classify(&engine, "classify", &[]).await;
        let mut watch = engine.watch(&id);
        let mut last = None;
        while let Some(progress) = tokio::time::timeout(WAIT, watch.next())
            .await
            .unwrap()
            .unwrap()
        {
            last = Some(progress);
        }
        let last = last.unwrap();
        assert_eq!(last.state, TaskState::Completed, "{name}");
        assert_eq!((last.steps_done, last.steps_total), (1, 1), "{name}");

        engine.inspect().idle().await;
        let mut batches = 0;
        let mut rows = 0;
        while let Ok(bump) = bumps.try_recv() {
            assert_eq!(&*bump.task_id, id, "{name}");
            if bump.slots.is_empty() {
                rows += 1;
            } else {
                batches += 1;
            }
        }
        // The step's results, and the finish: it was processing from the start.
        assert!(batches >= 1, "{name}: {batches} batch bumps");
        assert!(rows >= 1, "{name}: {rows} task bumps");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_and_delete_go_through_the_tasks_requests() {
    let tiny = Tiny::new();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (engine, _sink) = tiny.engine(scratch, CLASSIFY).await;
        assert!(
            matches!(
                engine.cancel("nope").await,
                Err(EngineError::UnknownTask(_))
            ),
            "{name}"
        );
        assert!(
            matches!(
                engine.delete_task("nope").await,
                Err(EngineError::UnknownTask(_))
            ),
            "{name}"
        );

        let id = classify(&engine, "classify", &[]).await;
        let inspect = engine.inspect();
        inspect.finished(&id).await;
        inspect.idle().await;
        // A finished task stays as it finished.
        engine.cancel(&id).await.unwrap();
        assert_eq!(
            inspect.task(&id).await.unwrap().state,
            TaskState::Completed,
            "{name}"
        );

        let tombstone = engine.delete_task(&id).await.unwrap();
        assert_eq!(tombstone.state, TaskState::Deleted, "{name}");
        // Again: the same tombstone.
        assert_eq!(engine.delete_task(&id).await.unwrap(), tombstone, "{name}");
        let read = engine.get(&id, TaskView::Full).await.unwrap().unwrap();
        assert_eq!(read.task.state, TaskState::Deleted, "{name}");
        assert!(read.task.results.is_empty(), "{name}");
        assert_eq!(inspect.in_flight(), 0, "{name}");
        assert_eq!(inspect.run_lost(&id), None, "{name}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_catalog_shows_each_model_with_its_labels_repo_revision_and_device() {
    let toml = format!(
        "{OCR}
        [models.hub]
        architecture = \"vit\"
        repo = \"org/model\"
        revision = \"v2\"
        enabled = false
        [models.pinned]
        architecture = \"vit\"
        path = \"{{models}}/vit\"
        id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}
        "
    );
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let (engine, _sink) = tiny.engine(&scratch, &toml).await;
    let catalog = engine.catalog();
    let names: Vec<_> = catalog.iter().map(|model| model.name.as_str()).collect();
    assert_eq!(names, ["hub", "ocr", "pinned", "toxicity"]);

    let hub = &catalog[0];
    assert_eq!(hub.architecture, Architecture::Vit);
    assert_eq!(hub.modality, MediaKind::Image);
    assert_eq!(hub.labels, ModelLabels::LabelsPending);
    assert_eq!(
        (hub.repo.as_str(), hub.revision.as_str()),
        ("org/model", "v2")
    );
    assert_eq!(hub.device, None, "a disabled model has no worker");

    // A model that reads text has no labels, and is never pending.
    let ocr = &catalog[1];
    assert_eq!(ocr.modality, MediaKind::Image);
    assert_eq!(ocr.labels, ModelLabels::Known(Vec::new()));

    let pinned = &catalog[2];
    let ModelLabels::Known(labels) = &pinned.labels else {
        panic!("{:?}", pinned.labels);
    };
    let labels: Vec<_> = labels.iter().map(|label| label.name.as_str()).collect();
    assert_eq!(labels, ["normal", "nsfw"]);
    // A `path` model has no repo or revision.
    assert_eq!((pinned.repo.as_str(), pinned.revision.as_str()), ("", ""));
    let device = pinned.device.unwrap();
    assert!(
        matches!(device, DeviceSpec::Cpu | DeviceSpec::Metal(0)),
        "{device}"
    );

    let toxicity = &catalog[3];
    assert_eq!(toxicity.modality, MediaKind::Text);
    assert_eq!(toxicity.device, Some(device));
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_are_staged_in_the_cache_base_the_path_hashes_use() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let (engine, _sink) = tiny.engine(&scratch, CLASSIFY).await;
    let base = engine.config().cache_base();
    assert_eq!(engine.upload_dir(), base.join("uploads"));
    // The build hashed the `path` model's files into the cache there.
    assert!(base.join(FileHashCache::FILE_NAME).is_file());

    let staged = engine.inspect().stage(b"bytes");
    assert_eq!(staged.parent(), Some(engine.upload_dir().as_path()));
    assert!(engine.uploads().is_staged(&staged));
    assert_eq!(engine.upload_idle_timeout(), Some(Duration::from_secs(60)));
    assert_eq!(
        engine.max_upload_bytes(),
        engine.config().limits.max_download_bytes()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_start_preloads_the_pinned_models_on_the_new_workers() {
    let toml = r#"
        [models.vit]
        architecture = "vit"
        path = "{models}/vit"
        id2label = { 0 = "normal", 1 = "nsfw" }
        keep_in_memory = true

        [[plans.classify.stages]]
        steps = [{ model = "vit" }]
    "#;
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let (engine, _sink) = tiny.engine(&scratch, toml).await;
    tokio::time::timeout(WAIT, engine.preloads_attempted())
        .await
        .unwrap();
    let status = engine.status();
    let vit = status.models.iter().find(|m| m.label == "vit").unwrap();
    assert!(vit.keep_in_memory);
    assert!(vit.loaded, "the pinned model loaded on its new worker");
    assert_eq!(vit.loads, 1);
    assert_eq!(status.in_flight, 0);
}
