use std::time::Duration;

use apollo_domain::{Input, MediaKind, TaskState};
use apollo_storage::TaskQuery;

use crate::testing::{Fixture, LIMITED, PIPELINE, image};
use crate::{EngineError, Run, Submission};

#[tokio::test]
async fn submissions_are_checked_against_models_and_pipelines() {
    let f = Fixture::with_config(PIPELINE).await;
    let check = |run: Run| f.engine.check_submission(&image(), &run);

    check(Run::Pipeline("moderation".into())).unwrap();
    check(Run::Models(vec!["nsfw".into(), "category".into()])).unwrap();
    assert!(matches!(
        check(Run::Pipeline("nope".into())),
        Err(EngineError::Invalid(_))
    ));
    assert!(matches!(
        check(Run::Models(vec!["nsfw".into(), "nsfw".into()])),
        Err(EngineError::Incompatible(_))
    ));
    assert!(matches!(
        check(Run::Models(vec!["general".into()])),
        Err(EngineError::Incompatible(_))
    ));
}

#[tokio::test]
async fn text_and_image_models_only_take_their_own_input() {
    let f = Fixture::with_config(
        r#"
        [limits]
        max_text = "10b"
        [models.toxicity]
        architecture = "bert"
        repo = "test/toxic-bert"
        [models.nsfw]
        architecture = "vit"
        repo = "test/nsfw"
        "#,
    )
    .await;
    let text = Input::Text("hello".into());
    let check = |input: &Input, model: &str| {
        f.engine
            .check_submission(input, &Run::Models(vec![model.into()]))
    };
    check(&text, "toxicity").unwrap();
    for (input, model, needle) in [
        (
            &text,
            "nsfw",
            "is an image model and does not take text input",
        ),
        (
            &image(),
            "toxicity",
            "is a text model and does not take image input",
        ),
        (
            &Input::Text("a much longer text".into()),
            "toxicity",
            "over the 10-byte limit",
        ),
    ] {
        let err = check(input, model).unwrap_err().to_string();
        assert!(err.contains(needle), "{err}");
    }

    let catalog = f.engine.catalog().await.unwrap();
    let toxicity = catalog
        .models
        .iter()
        .find(|m| m.name == "toxicity")
        .unwrap();
    assert_eq!(toxicity.accepts, [MediaKind::Text]);
}

#[tokio::test]
async fn a_model_limit_refuses_only_that_models_work() {
    let f = Fixture::with_config(LIMITED).await;
    let labels = |names: &[&str]| {
        names
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
    };
    let reason = |r: Result<crate::Reservation, EngineError>| match r {
        Err(EngineError::Overloaded { reason, .. }) => Some(reason),
        Err(e) => panic!("unexpected error {e}"),
        Ok(_) => None,
    };
    let ocr = Run::Models(labels(&["ocr"]));

    // Two OCR inputs fill its limit; the third is refused, nsfw still fits.
    let first = f.engine.reserve(&labels(&["ocr"])).unwrap();
    let _second = f.engine.reserve(&labels(&["ocr"])).unwrap();
    assert_eq!(
        reason(f.engine.reserve(&labels(&["ocr"]))),
        Some(crate::Overload::Model)
    );
    assert!(matches!(
        f.engine.check_submission(&image(), &ocr),
        Err(EngineError::Overloaded {
            reason: crate::Overload::Model,
            ..
        })
    ));
    let nsfw = f.engine.reserve(&labels(&["nsfw"])).unwrap();
    // An input running both models counts toward both.
    assert_eq!(
        reason(f.engine.reserve(&labels(&["nsfw", "ocr"]))),
        Some(crate::Overload::Model)
    );

    let status = f.engine.status().await;
    let admitted = |label: &str| {
        status
            .models
            .iter()
            .find(|m| m.label == label)
            .unwrap()
            .admitted
    };
    assert_eq!(
        (status.items_in_flight, admitted("ocr"), admitted("nsfw")),
        (3, 2, 1)
    );

    // A finished input gives its place back.
    drop(first);
    f.engine.check_submission(&image(), &ocr).unwrap();
    let _third = f.engine.reserve(&labels(&["ocr"])).unwrap();

    // [app].max_pending (4) still caps the total, whatever the model.
    let _fourth = f.engine.reserve(&labels(&["nsfw"])).unwrap();
    assert_eq!(
        reason(f.engine.reserve(&labels(&["nsfw"]))),
        Some(crate::Overload::Queue)
    );

    drop(nsfw);
    let text = f.engine.metrics_text().await;
    assert!(
        text.contains("apollo_submissions_overloaded_total{reason=\"model\"} 1"),
        "{text}"
    );
    assert!(
        text.contains("apollo_model_items_admitted{model=\"ocr\"} 2"),
        "{text}"
    );
}

#[tokio::test]
async fn a_submission_dropped_while_storing_still_runs_its_task() {
    let (f, release) = Fixture::held(false).await;
    let (engine, storage) = (f.engine, f.storage);

    // The client gives up while the task is being written.
    let gave_up = tokio::time::timeout(
        Duration::from_millis(100),
        engine.submit(Submission::local_file(), None),
    )
    .await;
    assert!(
        gave_up.is_err(),
        "the write is held, so the submit can't finish"
    );
    assert_eq!(engine.status().await.items_in_flight, 1);

    // The write then finishes, the task runs to its end, and the reservation
    // comes back.
    release.add_permits(1);
    engine.in_flight_drops_to_zero().await;
    let tasks = storage.load_incomplete_tasks().await.unwrap();
    assert!(tasks.is_empty(), "nothing is left unrun: {tasks:?}");
    let all = storage
        .list_tasks(&TaskQuery {
            owner: None,
            states: Vec::new(),
            created_after: None,
            created_before: None,
            limit: 10,
            after: None,
        })
        .await
        .unwrap();
    assert_eq!(all.tasks.len(), 1);
    assert_eq!(
        all.tasks[0].state,
        TaskState::Failed,
        "local files are refused"
    );
}

#[tokio::test]
async fn a_task_that_cant_be_stored_gives_its_reservation_back() {
    let (f, release) = Fixture::held(true).await;
    let engine = f.engine;
    release.add_permits(1);
    let err = engine
        .submit(Submission::local_file(), None)
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Storage(_)), "{err}");
    assert_eq!(engine.status().await.items_in_flight, 0);

    // Also when the caller went away before the write failed.
    let gave_up = tokio::time::timeout(
        Duration::from_millis(100),
        engine.submit(Submission::local_file(), None),
    )
    .await;
    assert!(gave_up.is_err());
    release.add_permits(1);
    engine.in_flight_drops_to_zero().await;
}
