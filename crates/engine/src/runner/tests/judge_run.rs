//! What a judge's run says and shows when it can't read what is stored, or is
//! printed.

use apollo_domain::cancel::CancelToken;
use apollo_domain::subject::Subject;
use apollo_storage::{Fence, StorageError, TaskSpec};

use super::fixture::{TOKEN, lease};
use crate::admission::Admission;
use crate::error::EngineError;
use crate::runner::judge_run::JudgeRun;
use crate::runner::{RunEnd, RunServices};
use crate::testing::config::JUDGED;
use crate::testing::live::TinyLive;
use crate::testing::plant_judge;
use crate::testing::store::Scratch;

const MARKER: &str = "s3cret";

#[tokio::test]
async fn a_policy_that_is_missing_or_unreadable_is_named_by_its_revision_and_never_quoted() {
    let tiny = TinyLive::new(JUDGED);
    let services = RunServices::default();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let unreadable = format!("{{\"{MARKER}\": 1}}");
        store
            .put_revision("broken", unreadable.as_bytes())
            .await
            .unwrap();
        for revision in ["absent", "broken"] {
            plant_judge(
                store.as_ref(),
                revision,
                Some("profiles"),
                revision,
                Some(&lease()),
            )
            .await;
            let task = store.get_task(revision).await.unwrap().unwrap();
            let cancel = CancelToken::new();
            let fence = Fence::Claim(TOKEN);
            let run = JudgeRun::new(
                store.as_ref(),
                &tiny.live,
                &task,
                fence,
                &cancel,
                &services,
                None,
            );

            let error = run.run().await.unwrap_err();

            let expected = match &error {
                EngineError::Precondition(_) => revision == "absent",
                EngineError::Storage(StorageError::Corrupt(_)) => revision == "broken",
                _ => false,
            };
            assert!(expected, "{revision}: {error:?}");
            let message = error.to_string();
            assert!(
                message.contains(&format!("policy revision `{revision}`")),
                "{message}"
            );
            assert!(!format!("{message} {error:?}").contains(MARKER));
            // The claim says the same, so the run gets to fail the task.
            assert!(run.missing_model().await.is_err());
        }
    })
    .await;
}

#[tokio::test]
async fn a_screened_judge_without_a_subject_secret_is_refused_and_not_judged() {
    let tiny = TinyLive::new(JUDGED);
    let services = RunServices::default();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let judge = tiny.live.judges.get(&"profiles".parse().unwrap()).unwrap();
        let policy = judge.policy().unwrap();
        let (revision, json) = (policy.revision(), policy.to_json());
        store
            .put_revision(&revision, json.as_bytes())
            .await
            .unwrap();
        plant_judge(
            store.as_ref(),
            "t",
            Some("profiles"),
            &revision,
            Some(&lease()),
        )
        .await;
        let task = store.get_task("t").await.unwrap().unwrap();
        let cancel = CancelToken::new();
        let run = JudgeRun::new(
            store.as_ref(),
            &tiny.live,
            &task,
            Fence::Claim(TOKEN),
            &cancel,
            &services,
            None,
        );
        let RunEnd::Screened(screened) = run.run().await.unwrap() else {
            panic!("{}: not screened", scratch.name());
        };

        let refused = run.conclude(&screened, &Admission::default()).await;

        let Err(EngineError::Precondition(message)) = refused.map(|outcome| outcome.finish) else {
            panic!("{}: judged without a secret", scratch.name());
        };
        assert_eq!(message, "this instance has no subject secret to judge with");
    })
    .await;
}

#[tokio::test]
async fn debug_of_a_screened_judge_shows_nothing_of_its_subject() {
    let tiny = TinyLive::new(JUDGED);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let judge = tiny.live.judges.get(&"profiles".parse().unwrap()).unwrap();
    let policy = judge.policy().unwrap();
    let (revision, json) = (policy.revision(), policy.to_json());
    store
        .put_revision(&revision, json.as_bytes())
        .await
        .unwrap();
    plant_judge(
        store.as_ref(),
        "t",
        Some("profiles"),
        &revision,
        Some(&lease()),
    )
    .await;
    let task = store.get_task("t").await.unwrap().unwrap();
    let cancel = CancelToken::new();
    let services = RunServices::default();
    let fence = Fence::Claim(TOKEN);
    let run = JudgeRun::new(
        store.as_ref(),
        &tiny.live,
        &task,
        fence,
        &cancel,
        &services,
        None,
    );

    let end = run.run().await.unwrap();

    assert!(matches!(end, RunEnd::Screened(_)));
    let shown = format!("{end:?}");
    let Some(TaskSpec::Subject(Subject { fields, .. })) = store
        .task_input("t")
        .await
        .unwrap()
        .map(|stored| stored.input)
    else {
        panic!("no subject");
    };
    assert!(shown.contains("screens: 1"), "{shown}");
    assert!(!fields.is_empty());
    for field in &fields {
        assert!(!shown.contains(&field.text), "{shown}");
    }
}
