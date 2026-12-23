//! What is read back of a judge task and of its sources.

use std::collections::BTreeMap;

use apollo_domain::model::ModelName;
use apollo_domain::task::{
    Input, MediaKind, RunProfile, SkipReason, StepState, Task, TaskKind, Url,
};
use apollo_domain::value::{Classification, Prediction, TextOutput, Value};
use apollo_domain::{ErrorKind, Modality, TaskError, TaskState};
use apollo_storage::dto::{
    OwnerScope, RequestMatch, SourceHead, SourceStep, TaskInput, TaskQuery, TaskRef, Update,
};
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Delivery, Fence, Finished, StorageError};

use super::judges::{
    claimed_judge, classify, create_judge, create_source, finish, judge_task, judged, judgement,
    new_judge, source_ref, subject,
};
use super::results::{TOKEN, lease, slot};
use super::samples::sample;
use super::tasks::plant_json;
use super::{Backend, Raw, on_every_backend};

fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(ToString::to_string).collect()
}

fn models(names: &[&str]) -> Vec<ModelName> {
    names.iter().map(|name| name.parse().unwrap()).collect()
}

#[tokio::test]
async fn the_head_of_a_source_says_whose_it_is_what_it_is_and_what_it_ran_over() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        let url = || Url {
            main: "https://example.com/s3cret".into(),
            fallback: None,
        };
        let upload = |kind| Input::Bytes {
            path: "uploads/s3cret".into(),
            kind,
        };
        let mut expected = Vec::new();
        for (id, input, modality) in [
            ("image", Input::Image(url()), Modality::Image),
            ("video", Input::Video(url()), Modality::Video),
            ("audio", Input::Audio(url()), Modality::Audio),
            ("text", Input::Text("s3cret".into()), Modality::Text),
            ("up-image", upload(MediaKind::Image), Modality::Image),
            ("up-video", upload(MediaKind::Video), Modality::Video),
            ("up-audio", upload(MediaKind::Audio), Modality::Audio),
            ("up-text", upload(MediaKind::Text), Modality::Text),
        ] {
            store.create_plain(&classify(id), input, None).await;
            expected.push(SourceHead {
                id: id.into(),
                owner: None,
                kind: TaskKind::Classify,
                state: TaskState::Queued,
                profile: RunProfile::Normal,
                modality: Some(modality),
            });
        }
        let finished = Task {
            owner: Some("bob".into()),
            profile: RunProfile::Calibration,
            ..classify("finished")
        };
        store
            .create_plain(&finished, Input::Image(url()), None)
            .await;
        let written = store
            .finish_plain(
                "finished",
                TaskState::Completed,
                None,
                Fence::Unchecked,
                Delivery::Off,
            )
            .await;
        assert_eq!(written, Finished::Written);
        expected.push(SourceHead {
            id: "finished".into(),
            owner: Some("bob".into()),
            state: TaskState::Completed,
            profile: RunProfile::Calibration,
            ..expected[0].clone()
        });
        create_source(store, "deleted").await;
        store.delete_task("deleted").await.unwrap().unwrap();
        expected.push(SourceHead {
            id: "deleted".into(),
            state: TaskState::Deleted,
            modality: None,
            ..expected[0].clone()
        });
        create_judge(store, "judge", Vec::new()).await;
        expected.push(SourceHead {
            id: "judge".into(),
            kind: TaskKind::Judge,
            modality: None,
            ..expected[0].clone()
        });

        let mut asked: Vec<String> = expected.iter().map(|head| head.id.clone()).collect();
        asked.extend(ids(&["unknown", "image"]));
        let mut heads = store.source_heads(&asked).await.unwrap();
        heads.sort_by(|a, b| a.id.cmp(&b.id));
        expected.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(heads, expected, "{}", backend.name);
        assert!(!format!("{heads:?}").contains("s3cret"));
        assert_eq!(store.source_heads(&[]).await.unwrap(), []);
    })
    .await;
}

#[tokio::test]
async fn the_sources_to_delete_are_found_and_deleted_though_their_content_cannot_be_read() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        for (id, owner) in [
            ("alices", Some("alice")),
            ("bobs", Some("bob")),
            ("nobodys", None),
            ("deleted", Some("alice")),
            ("unnamed", Some("alice")),
        ] {
            let task = Task {
                owner: owner.map(str::to_string),
                ..classify(id)
            };
            store
                .create_plain(&task, Input::Text("a text".into()), None)
                .await;
        }
        store.delete_task("deleted").await.unwrap().unwrap();
        // One source twice, and one that expired.
        let named = ["alices", "alices", "bobs", "nobodys", "deleted", "expired"];
        let refs = (0..).zip(named).map(|(part, id)| source_ref(part, id));
        create_judge(store, "j1", refs.collect()).await;
        backend
            .execute(
                "UPDATE task_refs SET copy_json = '{\"s3cret\":'",
                "UPDATE task_refs SET copy_json = '{\"s3cret\":'",
            )
            .await;
        plant_json(
            &backend, "task_inputs", "task_id", "alices", "spec_json", "{",
        )
        .await;
        assert!(store.task_refs("j1").await.is_err(), "{name}");
        assert!(store.source_heads(&ids(&["alices"])).await.is_err());

        for (scope, expected) in [
            (
                OwnerScope::All,
                &["alices", "bobs", "deleted", "nobodys"][..],
            ),
            (OwnerScope::Owner("alice".into()), &["alices", "deleted"]),
            (OwnerScope::Owner("carol".into()), &[]),
        ] {
            let mut found = store.source_ids("j1", &scope).await.unwrap();
            found.sort();
            assert_eq!(found, expected, "{name}: {scope:?}");
        }
        let unknown = store.source_ids("unknown", &OwnerScope::All).await;
        assert_eq!(unknown.unwrap(), [""; 0], "{name}");
        for id in ["alices", "j1"] {
            let deleted = store.delete_task(id).await.unwrap().unwrap();
            assert!(deleted.deleted_now, "{name}: {id}");
        }
        let left = store.source_ids("j1", &OwnerScope::All).await;
        assert_eq!(left.unwrap(), [""; 0], "{name}");
    })
    .await;
}

/// What a source's step stores: done, with `value`.
pub(super) fn done(model: &str, value: Value) -> Update {
    Update {
        model: model.parse().unwrap(),
        from_model: None,
        state: StepState::Done,
        value: Some(value),
        triggered: Vec::new(),
        content_hash: Some("ab".repeat(32)),
        low_quality: false,
        mr1: Some(format!("mr1-{model}")),
        complete: true,
        basis: None,
        error: None,
        retries: 0,
    }
}

/// The step `update` was stored as, without output or samples.
fn bare_step(step: &str, update: &Update) -> SourceStep {
    SourceStep {
        slot: slot(0, step),
        model: update.model.clone(),
        from_model: update.from_model.clone(),
        state: update.state.clone(),
        error: update.error.as_ref().map(|error| error.kind),
        mr1: update.mr1.clone(),
        low_quality: update.low_quality,
        complete: update.complete,
        value: None,
        samples: Vec::new(),
    }
}

#[tokio::test]
async fn every_step_of_120_sources_is_read_and_only_the_asked_models_have_output_and_samples() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        // Scores and times that differ per source, so a mix-up shows.
        let nsfw = |source: u16| {
            let score = f32::from(source) / 200.0;
            let value = Classification::new(vec![Prediction::new(1, "nsfw", score)]);
            Update {
                low_quality: source.is_multiple_of(2),
                ..done("nsfw", Value::Classification(value))
            }
        };
        let samples = |source: u16| {
            let at = |index: u32| f64::from(source) + f64::from(index) / 3.0;
            // Stored out of order.
            [2, 0, 1].map(|index| sample(index, at(index), at(index), 0.25))
        };
        let ocr = done("ocr", Value::Text(TextOutput::still("s3cret")));
        let gated = Update {
            from_model: Some("ocr".parse().unwrap()),
            state: StepState::Skipped(SkipReason::Gated {
                by: "gate".parse().unwrap(),
            }),
            value: None,
            mr1: None,
            complete: false,
            ..done("toxicity", ocr.value.clone().unwrap())
        };
        let failed = Update {
            model: "faces".parse().unwrap(),
            from_model: None,
            state: StepState::Failed,
            error: Some(TaskError::new(
                ErrorKind::Decode,
                "https://example.com/s3cret",
            )),
            ..gated.clone()
        };
        let name = |source: u16| format!("s{source}");
        for source in 0..120 {
            let id = name(source);
            create_source(store, &id).await;
            let updates = [
                (slot(0, "nsfw"), nsfw(source)),
                (slot(0, "ocr"), ocr.clone()),
                (slot(0, "toxicity"), gated.clone()),
                (slot(0, "faces"), failed.clone()),
            ];
            assert!(
                store
                    .write_batch(&id, Fence::Unchecked, &updates)
                    .await
                    .unwrap()
            );
            for step in ["nsfw", "ocr"] {
                assert!(
                    store
                        .append_samples(
                            &id,
                            &slot(0, step),
                            "mr1-old",
                            &samples(source),
                            Fence::Unchecked
                        )
                        .await
                        .unwrap()
                );
            }
        }
        create_source(store, "no-results").await;

        let mut asked: Vec<String> = (0..120).map(name).collect();
        asked.extend(ids(&["no-results", "unknown", "s0"]));
        let found = store
            .source_results(&asked, &models(&["nsfw", "faces", "unused"]))
            .await
            .unwrap();
        assert_eq!(found.len(), 120, "{}", backend.name);
        for source in 0..120 {
            let [last, first, second] = samples(source);
            let nsfw = nsfw(source);
            let expected = [
                bare_step("faces", &failed),
                SourceStep {
                    value: nsfw.value.clone(),
                    samples: [first, second, last]
                        .map(|sample| (sample, Some("mr1-old".into())))
                        .into(),
                    ..bare_step("nsfw", &nsfw)
                },
                bare_step("ocr", &ocr),
                bare_step("toxicity", &gated),
            ];
            let steps = &found[&name(source)];
            assert!(
                steps[..] == expected,
                "{}: {source}: {steps:?}",
                backend.name
            );
            assert!(!format!("{steps:?}").contains("s3cret"));
        }

        let none = store
            .source_results(&ids(&["s0"]), &[])
            .await
            .unwrap()
            .remove("s0")
            .unwrap();
        assert!(
            none.iter()
                .all(|step| step.value.is_none() && step.samples.is_empty()),
            "{}: {none:?}",
            backend.name
        );
        assert_eq!(none.len(), 4);
        let nothing = store.source_results(&[], &models(&["nsfw"])).await.unwrap();
        assert!(nothing.is_empty());
    })
    .await;
}

#[tokio::test]
async fn the_refs_of_a_task_read_back_as_created_in_part_order() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        let gone = TaskRef {
            copy: None,
            ..source_ref(2, "s2")
        };
        let mut timed = source_ref(10, "s1");
        let reading = &mut timed.copy.as_mut().unwrap().results[0].readings[0];
        // A frame time a plain JSON number doesn't read back exactly.
        reading.start = Some(1001.0 * 7.0 / 30_000.0);
        reading.end = Some(0.1 + 0.2);
        let created = [timed.clone(), source_ref(0, "s1"), gone.clone()];
        create_judge(store, "j1", created.into()).await;
        create_judge(store, "j2", vec![source_ref(5, "s1")]).await;
        create_judge(store, "bare", Vec::new()).await;
        assert_eq!(
            store.task_refs("j1").await.unwrap(),
            [source_ref(0, "s1"), gone, timed],
            "{}",
            backend.name
        );
        for id in ["bare", "unknown"] {
            assert_eq!(store.task_refs(id).await.unwrap(), [], "{id}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_judgement_reads_back_as_finished_alone_and_for_a_page_of_tasks() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        for (id, tier) in [("j1", "urgent"), ("j2", "low")] {
            claimed_judge(&backend, id).await;
            assert_eq!(finish(&backend, id, &judged(tier)).await, Finished::Written);
        }
        claimed_judge(&backend, "running").await;
        create_source(store, "classify").await;

        let first = store.judgement("j1").await.unwrap().unwrap();
        // Not `assert_eq!`: the `Debug` of a judgement doesn't show what differs.
        assert!(first == judgement("urgent"), "{}", backend.name);
        assert_eq!(
            first.sets[0].labels[0].audit_probability,
            Some(1.0 / 3.0),
            "{}",
            backend.name
        );
        for id in ["running", "classify", "unknown"] {
            assert!(store.judgement(id).await.unwrap().is_none(), "{id}");
        }

        let page = ids(&["j2", "running", "j1", "classify", "unknown", "j1"]);
        let found = store.judgements(&page).await.unwrap();
        let expected = BTreeMap::from([
            ("j1".to_string(), judgement("urgent")),
            ("j2".to_string(), judgement("low")),
        ]);
        assert!(found == expected, "{}: {:?}", backend.name, found.keys());
        assert!(store.judgements(&[]).await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_passthrough_is_empty_without_one_and_none_without_an_input() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        let passthrough = BTreeMap::from([("trace".to_string(), "x-1".to_string())]);
        let input = TaskInput {
            input: subject(&[]).into(),
            passthrough: passthrough.clone(),
        };
        for id in ["judge", "deleted"] {
            store
                .create_task(
                    &judge_task(id),
                    &input,
                    Some(&new_judge(Vec::new())),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        store.delete_task("deleted").await.unwrap().unwrap();
        create_judge(store, "without", Vec::new()).await;
        for (id, expected) in [
            ("judge", Some(passthrough)),
            ("without", Some(BTreeMap::new())),
            ("deleted", None),
            ("unknown", None),
        ] {
            assert_eq!(
                store.passthrough(id).await.unwrap(),
                expected,
                "{}: {id}",
                backend.name
            );
        }
    })
    .await;
}

#[tokio::test]
async fn a_request_match_tells_the_kind_the_secret_and_whether_the_task_is_deleted() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        let judge = new_judge(Vec::new());
        for owner in [None, Some("alice")] {
            for kind in [TaskKind::Classify, TaskKind::Judge] {
                for deleted in [false, true] {
                    let id = format!("{}-{}-{deleted}", owner.unwrap_or("anyone"), kind.as_str());
                    let is_judge = kind == TaskKind::Judge;
                    let task = Task {
                        owner: owner.map(str::to_string),
                        request_id: Some(id.clone()),
                        request_hash: Some("hash".into()),
                        ..if is_judge {
                            judge_task(&id)
                        } else {
                            classify(&id)
                        }
                    };
                    let input = if is_judge {
                        TaskInput::new(subject(&[]))
                    } else {
                        TaskInput::new(Input::Text("t".into()))
                    };
                    store
                        .create_task(&task, &input, is_judge.then_some(&judge), None, None)
                        .await
                        .unwrap();
                    if deleted {
                        store.delete_task(&id).await.unwrap().unwrap();
                    }
                    let found = store.task_by_request(owner, &id).await.unwrap().unwrap();
                    let expected = RequestMatch {
                        task_id: id,
                        kind,
                        deleted,
                        // What a tombstone keeps of it is the delete's concern.
                        request_hash: found.request_hash.clone(),
                        secret_id: is_judge.then(|| judge.secret_id.clone()),
                    };
                    assert_eq!(found, expected, "{}", backend.name);
                    if !deleted {
                        assert_eq!(found.request_hash.as_deref(), Some("hash"));
                    }
                }
            }
        }
    })
    .await;
}

/// Replaces the JSON of every copy stored for the task `id`.
async fn plant_copy(backend: &Backend, id: &str, json: &str) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            let planted = sqlx::query("UPDATE task_refs SET copy_json = ? WHERE task_id = ?")
                .bind(json)
                .bind(id)
                .execute(pool)
                .await
                .unwrap();
            assert_eq!(planted.rows_affected(), 1);
        }
        Raw::Surreal { client, .. } => {
            let planted: Vec<String> = client
                .query(
                    "UPDATE task_refs SET copy_json = $json WHERE task_id = $id
                     RETURN VALUE copy_json",
                )
                .bind(("id", id.to_string()))
                .bind(("json", json.to_string()))
                .await
                .unwrap()
                .take(0)
                .unwrap();
            assert_eq!(planted, [json]);
        }
    }
}

/// Asserts that a read failed over the stored `part` of the task `j1`, and
/// says nothing else.
#[track_caller]
fn assert_unreadable<T>(backend: &Backend, read: Result<T, StorageError>, part: &str) {
    let Err(error) = read else {
        panic!("{}: the broken {part} was read", backend.name);
    };
    assert!(
        matches!(&error, StorageError::Corrupt(message)
            if *message == format!("task `j1`: its stored {part} can't be read")),
        "{}: {error}",
        backend.name
    );
    assert!(!format!("{error:?} {error}").contains("s3cret"));
}

#[tokio::test]
async fn stored_json_that_cannot_be_read_is_named_without_its_text() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        store
            .create_task(
                &judge_task("j1"),
                &TaskInput::new(subject(&["s1"])),
                Some(&new_judge(vec![source_ref(1, "s1")])),
                Some(&lease(TOKEN)),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            finish(&backend, "j1", &judged("low")).await,
            Finished::Written
        );
        let all = TaskQuery {
            owner: None,
            states: Vec::new(),
            created_after: None,
            created_before: None,
            limit: 10,
            after: None,
        };
        // Of the wrong shape, which serde's own error quotes, and cut off.
        for broken in [r#""s3cret""#, r#"{"s3cret":"#] {
            plant_copy(&backend, "j1", broken).await;
            assert_unreadable(&backend, store.task_refs("j1").await, "copy of a source");
            plant_json(
                &backend, "judgements", "task_id", "j1", "judgement_json", broken,
            )
            .await;
            assert_unreadable(&backend, store.judgement("j1").await, "judgement");
            assert_unreadable(&backend, store.judgements(&ids(&["j1"])).await, "judgement");
            plant_json(
                &backend, "task_inputs", "task_id", "j1", "passthrough_json", broken,
            )
            .await;
            assert_unreadable(&backend, store.passthrough("j1").await, "passthrough");
            let subject = format!(r#"{{"Subject":{broken}}}"#);
            plant_json(
                &backend, "task_inputs", "task_id", "j1", "spec_json", &subject,
            )
            .await;
            assert_unreadable(&backend, store.task_input("j1").await, "subject");
            plant_json(&backend, "tasks", "id", "j1", "metadata_json", broken).await;
            assert_unreadable(&backend, store.get_task("j1").await, "metadata");
            assert_unreadable(&backend, store.list_tasks(&all).await, "metadata");
        }
    })
    .await;
}

#[tokio::test]
async fn a_sources_json_that_cannot_be_read_is_named_without_its_text() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create_source(store, "j1").await;
        let nsfw = done("nsfw", Value::Text(TextOutput::still("t")));
        store
            .write_batch("j1", Fence::Unchecked, &[(slot(0, "nsfw"), nsfw)])
            .await
            .unwrap();
        store
            .append_samples(
                "j1",
                &slot(0, "nsfw"),
                "mr1-a",
                &[sample(0, 0.0, 0.0, 0.5)],
                Fence::Unchecked,
            )
            .await
            .unwrap();
        let source = ids(&["j1"]);
        for (table, part) in [("samples", "sample"), ("results", "result")] {
            match &backend.raw {
                Raw::Sqlite { pool, .. } => {
                    sqlx::query(sqlx::AssertSqlSafe(format!(
                        r#"UPDATE {table} SET output_json = '"s3cret"'"#
                    )))
                    .execute(pool)
                    .await
                    .unwrap();
                }
                Raw::Surreal { client, .. } => {
                    client
                        .query(format!(r#"UPDATE {table} SET output_json = '"s3cret"'"#))
                        .await
                        .and_then(surrealdb::IndexedResults::check)
                        .unwrap();
                }
            }
            let read = store.source_results(&source, &models(&["nsfw"])).await;
            assert_unreadable(&backend, read, part);
        }
        // The output of a model that isn't asked for isn't read at all.
        assert_eq!(store.source_results(&source, &[]).await.unwrap().len(), 1);
        plant_json(
            &backend,
            "task_inputs",
            "task_id",
            "j1",
            "spec_json",
            r#"{"Text":["s3cret"]}"#,
        )
        .await;
        assert_unreadable(&backend, store.source_heads(&source).await, "input");
    })
    .await;
}

#[tokio::test]
async fn a_stored_secret_id_that_cannot_be_read_names_its_task_and_not_its_text() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        let task = Task {
            request_id: Some("r1".into()),
            ..judge_task("j1")
        };
        let judge = new_judge(Vec::new());
        store
            .create_task(
                &task,
                &TaskInput::new(subject(&[])),
                Some(&judge),
                None,
                None,
            )
            .await
            .unwrap();
        backend
            .execute(
                "UPDATE tasks SET secret_id = 's3cret' WHERE id = 'j1'",
                "UPDATE tasks:j1 SET secret_id = 's3cret'",
            )
            .await;
        let read = store.task_by_request(None, "r1").await;
        assert_unreadable(&backend, read, "secret id");
    })
    .await;
}
