use std::sync::Arc;

use apollo_domain::{Input, TaskState};

use crate::engine::blake3_hex;
use crate::testing::{config_in, pdq_config, ppm, wait_terminal};
use crate::{Engine, Run, Submission};

#[tokio::test]
async fn a_task_reports_its_inputs_blake3_without_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let toml = pdq_config(dir.path(), 1).replace("[cache]\n", "");
    let config = config_in(&dir, &toml);
    assert!(config.cache.is_none());
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let image = ppm(64, 64, 7);
    let task = engine
        .run_to_end(&storage, engine.upload(&image), Run::hash_only())
        .await;
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(
        task.items[0].content_hash.as_deref(),
        Some(blake3_hex(&image).as_str())
    );
}

#[tokio::test]
async fn an_upload_hashed_by_its_caller_is_not_hashed_again() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let image = ppm(64, 64, 7);
    // Not the image's hash, so a worker that hashed the file again would
    // replace it.
    let given = blake3_hex(b"hashed while staged");
    let submission = Submission {
        input: engine.upload(&image),
        run: Run::Models(vec!["hash".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: Some(given.clone()),
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    // Stored with the task.
    let task = storage.get_task(&id).await.unwrap().unwrap();
    assert_eq!(task.items[0].content_hash.as_deref(), Some(given.as_str()));
    let task = wait_terminal(&storage, &id).await;
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(task.items[0].content_hash.as_deref(), Some(given.as_str()));

    // A URL's content is only known once fetched: a hash given with it is
    // not stored.
    let submission = Submission {
        input: Input::Image(apollo_domain::Url {
            main: "file:///nonexistent/apollo-test.png".into(),
            fallback: None,
        }),
        run: Run::Models(vec!["hash".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: Some(given),
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    let task = storage.get_task(&id).await.unwrap().unwrap();
    assert_eq!(task.items[0].content_hash, None);
}
