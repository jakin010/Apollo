use apollo_domain::{Classification, ModelOutput, ModelResult, ModelState, TaskError};
use apollo_storage::{Fence, Storage};

use crate::{OPEN, sample_task};

/// What fired on a result, the config revision it was given under, and
/// whose gate stopped a pipeline, through creation, updates and failure.
pub(super) async fn exercise_results(store: &dyn Storage) {
    // Results a task is created with keep what fired, and their revision.
    let mut r1 = sample_task("R1");
    let mut fired = ModelResult::done(ModelOutput::Classification(Classification::default()));
    fired.triggered_labels = vec![2, 9];
    fired.low_quality = true;
    fired.config_revision = Some(format!("cfg1:{}", "b".repeat(64)));
    r1.items[0].results.insert("general".into(), fired.clone());
    store.create_task(&r1, None, None).await.unwrap();
    let got = store.get_task("R1").await.unwrap().unwrap();
    assert_eq!(got.items[0].results["general"], fired);
    assert_eq!(got.items[0].results["nsfw"], ModelResult::queued());
    assert_eq!(got.items[0].stopped_by, None);
    assert_eq!(got.items[0].content_hash, None);

    // An item that arrives with its content hash (an upload hashed while it
    // was staged) has it stored with the task.
    let mut hashed = sample_task("R-hashed");
    hashed.items[0].content_hash = Some("cd56".into());
    store.create_task(&hashed, None, None).await.unwrap();
    assert_eq!(
        store.get_task("R-hashed").await.unwrap().unwrap().items[0]
            .content_hash
            .as_deref(),
        Some("cd56")
    );

    // Failing the item keeps the results it leaves alone; a model failed
    // with it has nothing fired, whatever an earlier write of it said.
    let mut half = ModelResult::done(ModelOutput::Classification(Classification::default()));
    half.triggered_labels = vec![4];
    half.config_revision = Some("cfg1:half".into());
    store
        .upsert_model_result("R1", 0, "nsfw", &half, Fence::Unchecked)
        .await
        .unwrap();
    store
        .set_item_stopped_by("R1", 0, Some("general"), Fence::Unchecked)
        .await
        .unwrap();
    let err = TaskError::custom("boom");
    assert!(
        store
            .set_item_failed("R1", 0, &err, &["nsfw".to_string()], Fence::Unchecked, OPEN)
            .await
            .unwrap()
    );
    let got = store.get_task("R1").await.unwrap().unwrap();
    assert_eq!(got.items[0].results["general"], fired);
    let failed = &got.items[0].results["nsfw"];
    assert_eq!(failed.state, ModelState::Failed);
    assert!(failed.triggered_labels.is_empty() && !failed.low_quality);
    assert_eq!(failed.config_revision, None);
    assert_eq!(got.items[0].stopped_by.as_deref(), Some("general"));

    // A failed result keeps the revision its run recorded.
    let mut own = ModelResult::failed(TaskError::custom("model errored"));
    own.config_revision = Some("cfg1:own".into());
    store
        .upsert_model_result("R1", 0, "general", &own, Fence::Unchecked)
        .await
        .unwrap();
    let got = store.get_task("R1").await.unwrap().unwrap();
    assert_eq!(got.items[0].results["general"], own);

    // A name stored can be cleared again.
    assert!(
        store
            .set_item_stopped_by("R1", 0, None, Fence::Unchecked)
            .await
            .unwrap()
    );
    assert_eq!(
        store.get_task("R1").await.unwrap().unwrap().items[0].stopped_by,
        None
    );
}
