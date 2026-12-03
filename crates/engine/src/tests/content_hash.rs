use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::{Input, TaskState};

use crate::scheduler::blake3_hex;
use crate::testing::{config_in, pdq_config, ppm};
use crate::{Engine, Run, Submission};

#[tokio::test]
async fn a_task_reports_its_inputs_blake3_without_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let toml = pdq_config(dir.path(), 1).replace("[cache]\n", "");
    let config = config_in(&dir, &toml);
    assert!(config.cache.is_none());
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
    let image = ppm(64, 64, 7);
    let submission = Submission {
        input: engine.upload(&image),
        run: Run::Models(vec!["hash".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    };
    let id = engine.submit(submission, None).await.unwrap().id;
    let deadline = Instant::now() + Duration::from_secs(10);
    let task = loop {
        let task = storage.get_task(&id).await.unwrap().unwrap();
        if task.state.is_terminal() {
            break task;
        }
        assert!(Instant::now() < deadline, "{id} didn't finish");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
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
    let engine = Engine::new(Arc::new(config), storage.clone(), None);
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
    let deadline = Instant::now() + Duration::from_secs(10);
    let task = loop {
        let task = storage.get_task(&id).await.unwrap().unwrap();
        if task.state.is_terminal() {
            break task;
        }
        assert!(Instant::now() < deadline, "{id} didn't finish");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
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
