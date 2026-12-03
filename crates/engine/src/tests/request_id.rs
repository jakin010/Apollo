use std::time::Duration;

use apollo_domain::{Item, ItemState, Task, TaskState};

use crate::testing::{Fixture, NSFW, image, task};
use crate::{EngineError, Run, Submission};

#[tokio::test]
async fn a_repeated_request_id_returns_the_existing_task() {
    let f = Fixture::new().await;
    let mut earlier = task("earlier", TaskState::Completed, ItemState::Completed, None);
    earlier.request_id = Some("order-7".into());
    earlier.owner = Some("alice".into());
    f.storage.create_task(&earlier, None, None).await.unwrap();

    // The lookup comes first, so even a submission that would not validate
    // (no such model) gets the earlier task back.
    let submission = |rid: &str| Submission {
        input: image(),
        run: Run::Models(vec!["nope".into()]),
        metadata: Default::default(),
        request_id: Some(rid.into()),
        content_hash: None,
    };
    let same = f
        .engine
        .submit(submission("order-7"), Some("alice".into()))
        .await
        .unwrap();
    assert_eq!(
        same,
        crate::Submitted {
            id: "earlier".into(),
            existing: true
        }
    );
    // Another caller's key, or a new key, is a new submission.
    for (rid, owner) in [("order-7", Some("bob")), ("order-8", Some("alice"))] {
        let err = f
            .engine
            .submit(submission(rid), owner.map(str::to_string))
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::UnknownModel(_)), "{err}");
    }
}

#[tokio::test]
async fn a_repeat_waits_for_a_dropped_submission_to_be_stored() {
    let (f, release) = Fixture::held(false).await;
    let (engine, storage) = (f.engine, f.storage);
    let keyed = || Submission {
        request_id: Some("r".into()),
        ..Submission::local_file()
    };

    // The first caller gives up while its task is being stored.
    let gave_up =
        tokio::time::timeout(Duration::from_millis(100), engine.submit(keyed(), None)).await;
    assert!(gave_up.is_err());

    // A repeat, and the server's lookup, wait for that store rather than
    // treating the repeat as new.
    let repeat = tokio::spawn({
        let engine = engine.clone();
        async move { engine.submit(keyed(), None).await }
    });
    let lookup = tokio::spawn({
        let engine = engine.clone();
        async move { engine.find_request_settled(None, "r").await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!repeat.is_finished() && !lookup.is_finished());
    // Another key doesn't wait for that store.
    let other = tokio::time::timeout(
        Duration::from_millis(500),
        engine.find_request_settled(None, "other"),
    )
    .await
    .expect("an unrelated key isn't blocked");
    assert_eq!(other.unwrap(), None);

    release.add_permits(1); // only the first store; the repeat stores nothing
    // Bounded, so a broken lock fails here instead of hanging on the held store.
    let repeat = tokio::time::timeout(Duration::from_secs(10), repeat)
        .await
        .expect("the repeat finished")
        .unwrap()
        .unwrap();
    assert!(repeat.existing, "{repeat:?}");
    let stored = storage.find_task_by_request(None, "r").await.unwrap();
    assert_eq!(stored.as_deref(), Some(repeat.id.as_str()));
    assert_eq!(lookup.await.unwrap().unwrap(), stored);
    engine.in_flight_drops_to_zero().await;
}

#[tokio::test]
async fn a_keyed_tasks_id_comes_from_its_owner_and_key() {
    let id = crate::engine::request_task_id;
    assert_eq!(id(Some("alice"), "r"), id(Some("alice"), "r"));
    let ids = [
        id(Some("alice"), "r"),
        id(Some("bob"), "r"),
        id(Some("alice"), "s"),
        id(None, "r"),
        id(Some(""), "r"),
        // Where the owner ends can't be moved into the key.
        id(Some("al"), "icer"),
    ];
    let distinct: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(distinct.len(), ids.len(), "{ids:?}");
    for i in &ids {
        uuid::Uuid::parse_str(i).unwrap();
    }

    // A task stored under the key's id after this instance looked for the
    // key (by another instance) is the one the submission gets.
    let f = Fixture::with_config(NSFW).await;
    let first = Task::new(
        id(None, "k"),
        vec![Item::new(image(), vec!["nsfw".into()], None)],
        None,
    );
    f.storage.create_task(&first, None, None).await.unwrap();
    let keyed = Submission {
        request_id: Some("k".into()),
        ..Submission::local_file()
    };
    let got = f.engine.submit(keyed, None).await.unwrap();
    assert_eq!((got.id.as_str(), got.existing), (first.id.as_str(), true));
    assert_eq!(f.engine.status().await.items_in_flight, 0);
    let text = f.engine.metrics_text().await;
    assert!(
        text.contains("apollo_submissions_total{outcome=\"existing\"} 1"),
        "{text}"
    );
}
