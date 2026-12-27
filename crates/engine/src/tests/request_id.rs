//! A Classify's `request_id` through the handle: a repeat of the same
//! request gets its task, other content conflicts, and a rejection that
//! stored nothing leaves the key free.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{MediaKind, TaskState};
use apollo_storage::dto::TaskQuery;

use crate::Submitted;
use crate::error::{EngineError, Overload};
use crate::lifecycle::{Engine, Lifecycle};
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::held_create::HeldCreate;
use crate::testing::held_load::engine_with_load_hook;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::store::Scratch;
use crate::testing::{HeldLoad, wait_within};

const WAIT: Duration = Duration::from_secs(60);

fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config
}

/// The plan `classify` over a tiny image of `seed`, staged as a unary
/// request's `data`, under `request_id`.
async fn keyed(engine: &Engine, seed: u8, request_id: &str) -> ClassifySubmission {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, seed))
        .await
        .unwrap();
    ClassifySubmission {
        plan: PlanChoice::Named("classify".into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: Some(request_id.into()),
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    }
}

/// How many tasks are stored.
async fn stored(engine: &Engine) -> usize {
    let query = TaskQuery {
        owner: None,
        states: Vec::new(),
        created_after: None,
        created_before: None,
        limit: 10,
        after: None,
    };
    engine.list_tasks(&query).await.unwrap().tasks.len()
}

/// Waits for every task of `submitted` to finish completed, then for the
/// engine to go idle.
async fn completed(engine: &Engine, submitted: &[&Submitted]) {
    for submitted in submitted {
        let task = engine.wait_for(&submitted.id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{task:?}");
    }
    let inspect = engine.inspect();
    inspect.idle().await;
    inspect.in_flight_drops_to_zero().await;
}

/// Waits until only the `running` tasks count, and none as waiting.
async fn counted_out(engine: &Engine, running: usize) {
    let counts = || {
        let status = engine.status();
        (status.in_flight, status.waiting)
    };
    assert!(wait_within(WAIT, || counts() == (running, 0)).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_request_gets_its_task_and_other_content_under_its_key_conflicts() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let config = config(&folders, scratch, CLASSIFY);
        let engine = Engine::new(Arc::new(config), scratch.store(), None).unwrap();
        let alice = || Some("alice".to_string());

        let first = engine
            .classify(keyed(&engine, 1, "order-7").await, alice())
            .await
            .unwrap();
        assert!(!first.existing, "{name}");
        let repeat = engine
            .classify(keyed(&engine, 1, "order-7").await, alice())
            .await
            .unwrap();
        assert_eq!(
            repeat,
            Submitted {
                id: first.id.clone(),
                existing: true
            },
            "{name}"
        );

        // Other bytes, or another plan, under the same key.
        let other_bytes = keyed(&engine, 2, "order-7").await;
        let other_plan = ClassifySubmission {
            plan: PlanChoice::Models(vec!["vit".parse().unwrap()]),
            ..keyed(&engine, 1, "order-7").await
        };
        for submission in [other_bytes, other_plan] {
            let error = engine.classify(submission, alice()).await.unwrap_err();
            assert!(
                matches!(error, EngineError::RequestConflict { .. }),
                "{name}: {error}"
            );
            assert_eq!(
                error.to_string(),
                "request_id `order-7` belongs to a classify task with other content"
            );
        }

        // Another caller's key, or another key, is a new task.
        let bob = engine
            .classify(keyed(&engine, 1, "order-7").await, Some("bob".into()))
            .await
            .unwrap();
        let next = engine
            .classify(keyed(&engine, 1, "order-8").await, alice())
            .await
            .unwrap();
        for submitted in [&bob, &next] {
            assert!(!submitted.existing, "{name}");
            assert_ne!(submitted.id, first.id, "{name}");
        }
        assert_ne!(bob.id, next.id, "{name}");
        assert_eq!(stored(&engine).await, 3, "{name}");
        completed(&engine, &[&first, &bob, &next]).await;
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transient_rejection_leaves_the_request_id_free() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let config = Arc::new(config(
            &folders,
            scratch,
            &format!("[app]\nmax_pending = 1\nmax_concurrent = 1\n{CLASSIFY}"),
        ));
        let store = apollo_storage::store::open(&config.database).await.unwrap();
        // The task in flight waits at its model's load.
        let held = HeldLoad::new("vit");
        let lifecycle = Lifecycle::new();
        lifecycle.serving();
        let engine = engine_with_load_hook(
            Arc::clone(&config),
            store,
            None,
            "node".into(),
            lifecycle,
            held.hook(),
        );

        engine.recover().await.unwrap();

        // A full queue: one task runs and one waits.
        let busy = engine
            .classify(keyed(&engine, 1, "busy").await, None)
            .await
            .unwrap();
        counted_out(&engine, 1).await;
        // The first may count as waiting until the next count.
        let waits = async {
            loop {
                let waits = keyed(&engine, 4, "waits").await;
                if let Ok(waits) = engine.classify(waits, None).await {
                    return waits;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let waits = tokio::time::timeout(WAIT, waits).await.unwrap();
        let refused = engine.classify(keyed(&engine, 2, "r").await, None).await;
        assert!(
            matches!(
                refused,
                Err(EngineError::Overloaded {
                    reason: Overload::Queue,
                    ..
                })
            ),
            "{name}: {refused:?}"
        );
        held.release();
        completed(&engine, &[&busy, &waits]).await;
        counted_out(&engine, 0).await;

        // A task create the database refused.
        let (failing, release) = HeldCreate::new(scratch.store(), true);
        release.add_permits(1);
        let other = Engine::new(Arc::clone(&config), Arc::new(failing), None).unwrap();
        let failed = other.classify(keyed(&other, 3, "s").await, None).await;
        assert!(
            matches!(failed, Err(EngineError::Storage(_))),
            "{name}: {failed:?}"
        );
        other.shutdown().await;

        // Neither key was taken. One at a time: the queue holds one task.
        for (seed, request_id) in [(2, "r"), (3, "s")] {
            let stored = engine
                .classify(keyed(&engine, seed, request_id).await, None)
                .await
                .unwrap();
            assert!(!stored.existing, "{name}: {request_id}");
            completed(&engine, &[&stored]).await;
            counted_out(&engine, 0).await;
        }
        assert_eq!(stored(&engine).await, 4, "{name}");
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeat_sent_while_the_first_task_is_created_gets_that_task() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let config = Arc::new(config(&folders, scratch, CLASSIFY));
        let (held, release) = HeldCreate::new(scratch.store(), false);
        let engine = Engine::new(config, Arc::new(held), None).unwrap();

        // The first caller gives up while its task is being created.
        let submission = keyed(&engine, 1, "r").await;
        let gave_up = tokio::time::timeout(
            Duration::from_millis(100),
            engine.classify(submission, None),
        )
        .await;
        assert!(gave_up.is_err(), "{name}: the create is held");

        // The repeat finds no task yet, so it goes on to create one too.
        let repeat = tokio::spawn({
            let engine = engine.clone();
            async move {
                let submission = keyed(&engine, 1, "r").await;
                engine.classify(submission, None).await
            }
        });
        // The first create (queued first) lands; the repeat's, if it got
        // that far, then finds the key taken and reads the task back.
        release.add_permits(1);
        tokio::time::timeout(WAIT, async {
            while stored(&engine).await == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the first task is stored");
        release.add_permits(1);
        let repeat = tokio::time::timeout(WAIT, repeat)
            .await
            .expect("the repeat finished")
            .unwrap()
            .unwrap();
        assert!(repeat.existing, "{name}: {repeat:?}");
        assert_eq!(stored(&engine).await, 1, "{name}");
        completed(&engine, &[&repeat]).await;
        engine.shutdown().await;
    })
    .await;
}
