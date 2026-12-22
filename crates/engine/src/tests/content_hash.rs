//! The BLAKE3 of a task's input, stored with each result, and the
//! `expected_blake3` an upload is checked against.

use std::collections::BTreeMap;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{MediaKind, TaskState};
use apollo_storage::dto::TaskQuery;

use crate::error::EngineError;
use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::fixture::Fixture;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::store::Scratch;

const WAIT: Duration = Duration::from_secs(60);

/// The handle over `toml` on `scratch`'s database, the tiny models in
/// `folders`, webhooks off.
async fn engine(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Engine {
    let mut config: Config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    Fixture::engine(config, None).await.unwrap()
}

/// Classify of `image` under the plan `classify`, the upload expected to
/// hash to `expected`.
async fn classify(
    engine: &Engine, image: &[u8], expected: Option<[u8; 32]>,
) -> Result<String, EngineError> {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, image.to_vec())
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: expected,
        expected_size: None,
    };
    Ok(engine.classify(submission, None).await?.id)
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_result_carries_its_inputs_blake3_without_the_cache() {
    let folders = TinyLive::new("").into_shared().1;
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let engine = engine(&folders, scratch, CLASSIFY).await;
        assert!(engine.config().cache.is_none());
        let image = ppm(8, 8, 3);
        let id = classify(&engine, &image, None).await.unwrap();
        let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");

        let results = engine.inspect().results(&id).await;
        assert_eq!(results.len(), 1, "{name}");
        let content = blake3_hex(&image);
        assert_eq!(results[0].1.content_hash.as_deref(), Some(content.as_str()));
        // Nothing is cached without a `[cache]` table.
        let key = engine.live().workers.sr1("vit").unwrap();
        let entry = scratch
            .store()
            .cache_lookup(&content, "vit", &key, 0)
            .await
            .unwrap();
        assert_eq!(entry, None, "{name}");
        engine.inspect().idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_is_taken_only_when_it_hashes_to_the_expected_blake3() {
    let folders = TinyLive::new("").into_shared().1;
    let scratch = Scratch::sqlite().await;
    let engine = engine(&folders, &scratch, CLASSIFY).await;
    let image = ppm(8, 8, 3);

    let expected = *blake3::hash(&image).as_bytes();
    let id = classify(&engine, &image, Some(expected)).await.unwrap();
    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Completed);
    let results = engine.inspect().results(&id).await;
    assert_eq!(
        results[0].1.content_hash.as_deref(),
        Some(blake3_hex(&image).as_str())
    );

    // Bytes other than the request said: refused, and no task is stored.
    let other = *blake3::hash(b"hashed while staged").as_bytes();
    let refused = classify(&engine, &image, Some(other)).await;
    assert!(
        matches!(&refused, Err(EngineError::UploadMismatch(message)) if message.contains("expected_blake3")),
        "{refused:?}"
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
    assert_eq!(page.tasks.len(), 1, "{:?}", page.tasks);
    engine.inspect().idle().await;
}
