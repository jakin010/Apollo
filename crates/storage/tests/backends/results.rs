//! Step results and `write_batch`.

use std::time::Duration;

use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{Basis, Input, RunProfile, SkipReason, StepState, Task, TaskKind};
use apollo_domain::value::{Classification, Prediction, TextOutput, Value};
use apollo_domain::{TaskError, TaskState};
use apollo_storage::dto::Update;
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{ClaimMode, Fence, Lease, StorageError};

use super::deletes::plant_output;
use super::judges::race;
use super::tasks::assert_hides;
use super::{Backend, Raw, on_every_backend};

pub(crate) const TOKEN: &str = "claim-1";

pub(crate) fn lease(token: &str) -> Lease<'_> {
    Lease {
        token,
        node: "node-a",
        process: "p1",
        ttl: Duration::from_secs(60),
    }
}

/// Creates the task `id`, claimed as [`TOKEN`].
pub(crate) async fn claimed_task(backend: &Backend, id: &str) {
    let task = Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    backend
        .store
        .create_plain(&task, Input::Text("t".into()), Some(&lease(TOKEN)))
        .await;
}

pub(crate) fn slot(part: u32, step: &str) -> Slot {
    Slot::Unit {
        unit: Unit::Part(part),
        step: step.parse().unwrap(),
    }
}

pub(crate) fn field_slot(field: u32, step: &str) -> Slot {
    Slot::Unit {
        unit: Unit::Field(field),
        step: step.parse().unwrap(),
    }
}

/// The task's change marker and `updated_at`.
pub(crate) async fn changes(backend: &Backend, id: &str) -> (i64, i64) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query_as("SELECT changes, updated_at FROM tasks WHERE id = ?")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap()
        }
        Raw::Surreal { client, .. } => {
            let row: Vec<i64> = client
                .query("RETURN [type::record('tasks', $id).changes, type::record('tasks', $id).updated_at]")
                .bind(("id", id.to_string()))
                .await
                .unwrap()
                .take(0)
                .unwrap();
            (row[0], row[1])
        }
    }
}

/// Sets `updated_at` of the task `id`, so a write that advances it shows.
async fn set_updated_at(backend: &Backend, id: &str, updated_at: i64) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query("UPDATE tasks SET updated_at = ? WHERE id = ?")
                .bind(updated_at)
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query("UPDATE type::record('tasks', $id) SET updated_at = $ts")
                .bind(("id", id.to_string()))
                .bind(("ts", updated_at))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

/// Clears the claim on the task `id`, as a hand-back does.
pub(crate) async fn clear_claim(backend: &Backend, id: &str) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query("UPDATE tasks SET claim = NULL WHERE id = ?")
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query("UPDATE type::record('tasks', $id) SET claim = NONE")
                .bind(("id", id.to_string()))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

/// Makes the database refuse a row of `table` whose `column` is `value`, so
/// a write fails part-way through.
pub(crate) async fn refuse(backend: &Backend, table: &str, column: &str, value: &str) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE TRIGGER refuse_{table} BEFORE INSERT ON {table}
                 WHEN NEW.{column} = {value}
                 BEGIN SELECT RAISE(ABORT, 'refused'); END"
            )))
            .execute(pool)
            .await
            .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query(format!(
                    "DEFINE FIELD {column} ON TABLE {table} ASSERT $value != {value}"
                ))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

/// Makes the database refuse to delete the result of `step`, so a clear fails
/// part-way through.
async fn refuse_to_clear(backend: &Backend, step: &str) {
    let sqlite = format!(
        "CREATE TRIGGER refuse_to_clear BEFORE DELETE ON results WHEN OLD.step = '{step}'
         BEGIN SELECT RAISE(ABORT, 'refused'); END"
    );
    let surreal = format!(
        "DEFINE EVENT refuse_to_clear ON TABLE results
         WHEN $event = 'DELETE' AND $before.step = '{step}' THEN {{ THROW 'refused' }}"
    );
    backend.execute(&sqlite, &surreal).await;
}

fn classification(score: f32) -> Value {
    Value::Classification(Classification::new(vec![
        Prediction::new(1, "nsfw", score),
        Prediction::new(0, "safe", 1.0 - score),
    ]))
}

pub(crate) fn update(state: StepState) -> Update {
    Update {
        model: "nsfw".parse().unwrap(),
        from_model: None,
        state,
        value: None,
        triggered: Vec::new(),
        content_hash: None,
        low_quality: false,
        mr1: None,
        complete: false,
        basis: None,
        error: None,
        retries: 0,
    }
}

pub(crate) fn done(score: f32) -> Update {
    Update {
        value: Some(classification(score)),
        triggered: vec![1],
        content_hash: Some("c".repeat(64)),
        mr1: Some("mr1-a".into()),
        complete: true,
        ..update(StepState::Done)
    }
}

pub(crate) fn failed(message: &str) -> Update {
    Update {
        error: Some(TaskError::custom(message)),
        retries: 2,
        ..update(StepState::Failed)
    }
}

pub(crate) fn skipped(by: &str) -> Update {
    update(StepState::Skipped(SkipReason::Gated {
        by: by.parse().unwrap(),
    }))
}

#[tokio::test]
async fn a_batch_writes_every_slot_and_reads_back_in_slot_order() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let ocr = Update {
            model: "ocr".parse().unwrap(),
            value: Some(Value::Text(TextOutput::still("read"))),
            low_quality: true,
            basis: Some(Basis::Dataset),
            ..done(0.5)
        };
        let tox = Update {
            model: "toxicity".parse().unwrap(),
            from_model: Some("ocr".parse().unwrap()),
            ..done(0.1)
        };
        let batch = vec![
            (slot(10, "nsfw"), done(0.9)),
            (slot(2, "tox"), tox),
            (slot(2, "ocr"), ocr),
            (slot(0, "nsfw"), update(StepState::Running)),
            (slot(1, "nsfw"), failed("the model failed")),
            (slot(1, "tox"), skipped("nsfw")),
            (slot(3, "nsfw"), update(StepState::Cancelled)),
            (slot(4, "nsfw"), update(StepState::Queued)),
        ];
        let written = backend
            .store
            .write_batch("t1", Fence::Claim(TOKEN), &batch)
            .await
            .unwrap();
        assert!(written, "{}", backend.name);
        let mut expected = batch.clone();
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            backend.store.results("t1").await.unwrap(),
            expected,
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_stored_output_that_cant_be_read_gives_its_position_not_its_text() {
    const MARKER: &str = "secret words";
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        backend
            .store
            .write_batch("t1", Fence::Claim(TOKEN), &[(slot(0, "nsfw"), done(0.5))])
            .await
            .unwrap();
        for (json, expected) in [
            (
                format!(r#"{{"Text":"{MARKER}"}}"#),
                "serialization error: JSON of the wrong shape at line 1 column 22",
            ),
            (
                format!(r#"{{"Text":{{"text":"{MARKER}"}},"#),
                "serialization error: invalid JSON syntax at line 1 column 31",
            ),
            (
                format!(r#"{{"Text":{{"text":"{MARKER}"#),
                "serialization error: JSON that ends early at line 1 column 29",
            ),
        ] {
            plant_output(&backend, "t1", 0, "nsfw", &json).await;
            let error = backend.store.results("t1").await.unwrap_err();
            assert_eq!(error.to_string(), expected, "{}: {json}", backend.name);
            assert!(matches!(error, StorageError::Serde(_)), "{error:?}");
            assert_hides(&error, MARKER);
        }
    })
    .await;
}

#[tokio::test]
async fn a_result_that_cant_be_decoded_isnt_reported_as_a_failed_database() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let batch = [(slot(0, "nsfw"), done(0.5))];
        let written = backend
            .store
            .write_batch("t1", Fence::Claim(TOKEN), &batch)
            .await;
        assert!(written.unwrap(), "{}", backend.name);
        backend
            .execute(
                "UPDATE results SET retries = 'x'",
                "UPDATE results SET retries = NONE",
            )
            .await;
        let error = backend.store.results("t1").await.unwrap_err();
        let undecodable = matches!(error, StorageError::Undecodable(_));
        assert!(undecodable, "{}: {error:?}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn one_batch_advances_the_change_marker_once_whatever_its_size() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        set_updated_at(&backend, "t1", 0).await;
        let batch: Vec<_> = (0..7)
            .map(|part| (slot(part, "nsfw"), update(StepState::Running)))
            .collect();
        assert!(
            backend
                .store
                .write_batch("t1", Fence::Claim(TOKEN), &batch)
                .await
                .unwrap()
        );
        let (count, updated_at) = changes(&backend, "t1").await;
        assert_eq!(count, 1, "{}", backend.name);
        assert!(updated_at > 0, "{}", backend.name);
        let one = [(slot(0, "nsfw"), done(0.2))];
        backend
            .store
            .write_batch("t1", Fence::Claim(TOKEN), &one)
            .await
            .unwrap();
        assert_eq!(changes(&backend, "t1").await.0, 2, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_stale_cleared_or_missing_claim_writes_nothing_and_says_so() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let batch = [(slot(0, "nsfw"), done(0.9)), (slot(0, "ocr"), done(0.1))];
        let store = &backend.store;
        assert!(
            !store
                .write_batch("t1", Fence::Claim("other"), &batch)
                .await
                .unwrap()
        );
        assert!(
            !store
                .write_batch("none", Fence::Claim(TOKEN), &batch)
                .await
                .unwrap()
        );
        assert!(
            !store
                .write_batch("none", Fence::Unchecked, &batch)
                .await
                .unwrap()
        );
        assert!(
            store.results("t1").await.unwrap().is_empty(),
            "{}",
            backend.name
        );
        assert!(
            store.results("none").await.unwrap().is_empty(),
            "{}",
            backend.name
        );
        assert_eq!(changes(&backend, "t1").await.0, 0, "{}", backend.name);

        clear_claim(&backend, "t1").await;
        assert!(
            !store
                .write_batch("t1", Fence::Claim(TOKEN), &batch)
                .await
                .unwrap()
        );
        assert!(
            store.results("t1").await.unwrap().is_empty(),
            "{}",
            backend.name
        );
        assert_eq!(changes(&backend, "t1").await.0, 0, "{}", backend.name);

        // Unchecked writes whatever the claim.
        assert!(
            store
                .write_batch("t1", Fence::Unchecked, &batch)
                .await
                .unwrap()
        );
        assert_eq!(
            store.results("t1").await.unwrap().len(),
            2,
            "{}",
            backend.name
        );
        assert_eq!(changes(&backend, "t1").await.0, 1, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn an_empty_batch_writes_nothing() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let written = backend
            .store
            .write_batch("t1", Fence::Claim(TOKEN), &[])
            .await
            .unwrap();
        assert!(!written, "{}", backend.name);
        assert_eq!(changes(&backend, "t1").await.0, 0, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_finished_slot_keeps_its_first_finish() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let fence = Fence::Claim(TOKEN);
        let first = [
            (slot(0, "a"), done(0.9)),
            (slot(0, "b"), failed("first")),
            (slot(0, "c"), skipped("a")),
            (slot(0, "d"), update(StepState::Cancelled)),
            (slot(0, "e"), update(StepState::Queued)),
        ];
        store.write_batch("t1", fence, &first).await.unwrap();
        // Later writes to every slot, finished or not; and two writes to one
        // slot in one batch, where the first finishes it.
        let later = [
            (slot(0, "a"), update(StepState::Running)),
            (slot(0, "b"), done(0.1)),
            (slot(0, "c"), failed("later")),
            (slot(0, "d"), done(0.2)),
            (slot(0, "e"), update(StepState::Running)),
            (slot(0, "f"), done(0.3)),
            (slot(0, "f"), failed("too late")),
        ];
        assert!(store.write_batch("t1", fence, &later).await.unwrap());
        let mut expected = vec![
            first[0].clone(),
            first[1].clone(),
            first[2].clone(),
            first[3].clone(),
            later[4].clone(),
            later[5].clone(),
        ];
        assert_eq!(
            store.results("t1").await.unwrap(),
            expected,
            "{}",
            backend.name
        );
        // An unfinished slot moves on until it finishes.
        let finish = [(slot(0, "e"), done(0.4))];
        store.write_batch("t1", fence, &finish).await.unwrap();
        expected[4] = finish[0].clone();
        assert_eq!(
            store.results("t1").await.unwrap(),
            expected,
            "{}",
            backend.name
        );
        // Unchecked doesn't overwrite a finish either.
        let unchecked = [(slot(0, "a"), failed("unchecked"))];
        store
            .write_batch("t1", Fence::Unchecked, &unchecked)
            .await
            .unwrap();
        assert_eq!(
            store.results("t1").await.unwrap(),
            expected,
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_batch_that_fails_part_way_writes_nothing() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        store
            .write_batch(
                "t1",
                Fence::Claim(TOKEN),
                &[(slot(0, "a"), update(StepState::Running))],
            )
            .await
            .unwrap();
        refuse(&backend, "results", "step", "'boom'").await;
        let batch = [
            (slot(0, "a"), done(0.9)),
            (slot(1, "a"), done(0.8)),
            (slot(0, "boom"), done(0.7)),
            (slot(2, "a"), done(0.6)),
        ];
        let result = store.write_batch("t1", Fence::Claim(TOKEN), &batch).await;
        assert!(result.is_err(), "{}: {result:?}", backend.name);
        assert_eq!(
            store.results("t1").await.unwrap(),
            [(slot(0, "a"), update(StepState::Running))],
            "{}",
            backend.name
        );
        assert_eq!(changes(&backend, "t1").await.0, 1, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn results_are_the_tasks_own() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        claimed_task(&backend, "t2").await;
        let store = &backend.store;
        let fence = Fence::Claim(TOKEN);
        store
            .write_batch("t1", fence, &[(slot(0, "a"), done(0.1))])
            .await
            .unwrap();
        store
            .write_batch("t2", fence, &[(slot(0, "a"), done(0.2))])
            .await
            .unwrap();
        assert_eq!(
            store.results("t1").await.unwrap(),
            [(slot(0, "a"), done(0.1))],
            "{}",
            backend.name
        );
        assert_eq!(changes(&backend, "t2").await.0, 1, "{}", backend.name);
        assert!(store.results("t3").await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_new_holder_reads_back_the_slots_finished_before_the_takeover() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let before = [
            (slot(0, "nsfw"), done(0.9)),
            (slot(0, "ocr"), done(0.1)),
            (slot(0, "tox"), update(StepState::Running)),
        ];
        assert!(
            store
                .write_batch("t1", Fence::Claim(TOKEN), &before)
                .await
                .unwrap()
        );

        let taken = store
            .claim_task("t1", &lease("claim-2"), ClaimMode::Force, Duration::ZERO)
            .await
            .unwrap();
        assert!(taken.is_some(), "{}", backend.name);

        // The first holder writes nothing any more.
        let stale = [
            (slot(0, "tox"), failed("stale")),
            (slot(1, "nsfw"), done(0.5)),
        ];
        assert!(
            !store
                .write_batch("t1", Fence::Claim(TOKEN), &stale)
                .await
                .unwrap()
        );

        let read = store.results("t1").await.unwrap();
        assert_eq!(read, before, "{}", backend.name);
        let finished: Vec<_> = read
            .iter()
            .filter(|(_, update)| update.state.is_finished())
            .map(|(slot, _)| slot.clone())
            .collect();
        assert_eq!(
            finished,
            [slot(0, "nsfw"), slot(0, "ocr")],
            "{}",
            backend.name
        );

        // The new holder reruns only the unfinished slot.
        let rerun = [(slot(0, "tox"), done(0.3))];
        assert!(
            store
                .write_batch("t1", Fence::Claim("claim-2"), &rerun)
                .await
                .unwrap()
        );
        let mut expected = before.to_vec();
        expected[2] = rerun[0].clone();
        assert_eq!(
            store.results("t1").await.unwrap(),
            expected,
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn concurrent_batches_each_land_and_bump_once() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let batches: Vec<Vec<(Slot, Update)>> = (0..8)
            .map(|part| {
                vec![
                    (slot(part, "a"), done(0.1)),
                    (slot(part, "b"), update(StepState::Running)),
                ]
            })
            .collect();
        let written = futures::future::join_all(
            batches
                .iter()
                .map(|batch| store.write_batch("t1", Fence::Claim(TOKEN), batch)),
        )
        .await;
        for written in written {
            assert!(written.unwrap(), "{}", backend.name);
        }
        assert_eq!(
            store.results("t1").await.unwrap().len(),
            16,
            "{}",
            backend.name
        );
        assert_eq!(changes(&backend, "t1").await.0, 8, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn racing_finishes_of_one_slot_leave_exactly_one() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let finishes: Vec<[(Slot, Update); 1]> = (0..6)
            .map(|i| {
                if i % 2 == 0 {
                    [(slot(0, "a"), done(0.1 * i as f32))]
                } else {
                    [(slot(0, "a"), failed(&format!("writer {i}")))]
                }
            })
            .collect();
        futures::future::join_all(
            finishes
                .iter()
                .map(|batch| store.write_batch("t1", Fence::Claim(TOKEN), batch)),
        )
        .await
        .into_iter()
        .for_each(|written| assert!(written.unwrap()));
        let read = store.results("t1").await.unwrap();
        assert_eq!(read.len(), 1, "{}", backend.name);
        assert!(
            finishes.iter().any(|batch| batch[0] == read[0]),
            "{}: {read:?}",
            backend.name
        );
        assert_eq!(changes(&backend, "t1").await.0, 6, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_takeover_racing_a_batch_leaves_it_all_or_nothing() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let batch: Vec<_> = (0..20).map(|part| (slot(part, "a"), done(0.5))).collect();
        let other = lease("claim-2");
        let (written, taken) = tokio::join!(
            store.write_batch("t1", Fence::Claim(TOKEN), &batch),
            store.claim_task("t1", &other, ClaimMode::Force, Duration::ZERO),
        );
        assert!(taken.unwrap().is_some(), "{}", backend.name);
        let stored = store.results("t1").await.unwrap().len();
        if written.unwrap() {
            assert_eq!(stored, 20, "{}", backend.name);
            assert_eq!(changes(&backend, "t1").await.0, 1, "{}", backend.name);
        } else {
            assert_eq!(stored, 0, "{}", backend.name);
            assert_eq!(changes(&backend, "t1").await.0, 0, "{}", backend.name);
        }
    })
    .await;
}

/// Finished, failed, skipped and running slots of parts 0, 1 and 10 and of
/// fields 0 and 1, in slot order.
fn screens() -> Vec<(Slot, Update)> {
    vec![
        (slot(0, "a"), done(0.1)),
        (slot(0, "b"), failed("part 0")),
        (slot(0, "c"), skipped("a")),
        (slot(0, "d"), update(StepState::Running)),
        (slot(1, "a"), done(0.2)),
        (slot(10, "a"), done(0.3)),
        (field_slot(0, "a"), done(0.4)),
        (field_slot(1, "a"), done(0.5)),
        (field_slot(1, "b"), failed("field 1")),
        (field_slot(1, "c"), skipped("a")),
    ]
}

#[tokio::test]
async fn a_clear_removes_every_result_of_its_units_and_no_other() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        let fence = Fence::Claim(TOKEN);
        for id in ["t1", "t2"] {
            claimed_task(&backend, id).await;
            assert!(store.write_batch(id, fence, &screens()).await.unwrap());
        }
        set_updated_at(&backend, "t1", 0).await;

        let units = [Unit::Part(0), Unit::Field(1), Unit::Part(0), Unit::Part(7)];
        assert!(store.clear_results("t1", fence, &units).await.unwrap());

        let mut left = screens();
        left.retain(|(Slot::Unit { unit, .. }, _)| !units.contains(unit));
        assert_eq!(left.len(), 3);
        assert_eq!(store.results("t1").await.unwrap(), left, "{}", backend.name);
        assert_eq!(
            store.results("t2").await.unwrap(),
            screens(),
            "{}",
            backend.name
        );
        // One step of the marker for the batch, one for the clear.
        let (count, updated_at) = changes(&backend, "t1").await;
        assert_eq!(count, 2, "{}", backend.name);
        assert!(updated_at > 0, "{}", backend.name);
        assert_eq!(changes(&backend, "t2").await.0, 1, "{}", backend.name);

        // Units without results: the claim holds, so the answer is `true`.
        assert!(store.clear_results("t1", fence, &units).await.unwrap());
        assert_eq!(store.results("t1").await.unwrap(), left);
    })
    .await;
}

#[tokio::test]
async fn a_clear_that_fails_part_way_changes_nothing() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let fence = Fence::Claim(TOKEN);
        let batch = ["a", "boom", "c"].map(|step| (slot(0, step), done(0.5)));
        assert!(store.write_batch("t1", fence, &batch).await.unwrap());
        refuse_to_clear(&backend, "boom").await;
        let before = backend.dump().await;
        let cleared = store.clear_results("t1", fence, &[Unit::Part(0)]).await;
        assert!(cleared.is_err(), "{}: {cleared:?}", backend.name);
        assert_eq!(backend.dump().await, before, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_cleared_slot_takes_a_new_finish() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let fence = Fence::Claim(TOKEN);
        let first = [(slot(0, "a"), done(0.1)), (slot(1, "a"), done(0.2))];
        let second = [(slot(0, "a"), done(0.8)), (slot(1, "a"), done(0.9))];
        store.write_batch("t1", fence, &first).await.unwrap();
        store
            .clear_results("t1", fence, &[Unit::Part(0)])
            .await
            .unwrap();
        store.write_batch("t1", fence, &second).await.unwrap();
        assert_eq!(
            store.results("t1").await.unwrap(),
            [second[0].clone(), first[1].clone()],
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_clear_with_a_stale_cleared_or_missing_claim_removes_nothing_and_says_so() {
    on_every_backend(|backend| async move {
        claimed_task(&backend, "t1").await;
        let store = &backend.store;
        let fence = Fence::Claim(TOKEN);
        let units = [Unit::Part(0), Unit::Field(1)];
        store.write_batch("t1", fence, &screens()).await.unwrap();
        for (id, fence, units) in [
            ("t1", Fence::Claim("other"), &units[..]),
            ("none", fence, &units),
            ("none", Fence::Unchecked, &units),
            ("t1", fence, &[]),
        ] {
            assert!(
                !store.clear_results(id, fence, units).await.unwrap(),
                "{}: {id}, {} units",
                backend.name,
                units.len()
            );
        }
        clear_claim(&backend, "t1").await;
        assert!(!store.clear_results("t1", fence, &units).await.unwrap());
        assert_eq!(
            store.results("t1").await.unwrap(),
            screens(),
            "{}",
            backend.name
        );
        assert_eq!(changes(&backend, "t1").await.0, 1, "{}", backend.name);

        // Unchecked clears whatever the claim.
        assert!(
            store
                .clear_results("t1", Fence::Unchecked, &units)
                .await
                .unwrap()
        );
        assert_eq!(
            store.results("t1").await.unwrap().len(),
            3,
            "{}",
            backend.name
        );
        assert_eq!(changes(&backend, "t1").await.0, 2, "{}", backend.name);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clear_racing_a_delete_never_changes_the_tombstone() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        // A clear that lands on a tombstone fails.
        backend
            .execute(
                "CREATE TRIGGER tombstone_changed BEFORE UPDATE OF changes ON tasks
                 WHEN OLD.state = 'deleted'
                 BEGIN SELECT RAISE(ABORT, 'a tombstone changed'); END",
                "DEFINE EVENT tombstone_changed ON tasks
                 WHEN $before.state = 'deleted' AND $before.changes != $after.changes
                 THEN { THROW 'a tombstone changed' }",
            )
            .await;
        let units = [Unit::Part(0), Unit::Field(1)];
        for round in 0..20u64 {
            let id = format!("race-{round}");
            claimed_task(&backend, &id).await;
            let fence = Fence::Claim(TOKEN);
            store.write_batch(&id, fence, &screens()).await.unwrap();
            let (cleared, deleted) = race(
                round,
                store.clear_results(&id, fence, &units),
                store.delete_task(&id),
            )
            .await;
            let context = format!("{} round {round}", backend.name);
            // One step of the marker for the batch, one for a clear that landed.
            let expected = if cleared.unwrap() { 2 } else { 1 };
            assert!(deleted.unwrap().unwrap().deleted_now, "{context}");
            assert_eq!(changes(&backend, &id).await.0, expected, "{context}");
            let state = store.get_task(&id).await.unwrap().unwrap().state;
            assert_eq!(state, TaskState::Deleted, "{context}");
            assert!(store.results(&id).await.unwrap().is_empty(), "{context}");
            assert!(!store.clear_results(&id, fence, &units).await.unwrap());
        }
    })
    .await;
}
