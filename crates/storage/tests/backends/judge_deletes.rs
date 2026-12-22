//! What a delete or retention removes of a judge task and of its sources, and
//! what it keeps.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use apollo_domain::slot::Unit;
use apollo_domain::subject::{AttributeValue, CopiedText, PartContent};
use apollo_domain::task::Task;
use apollo_domain::value::{Classification, Prediction, TextOutput, Value};
use apollo_domain::{SystemTimeExt, TaskError, TaskState};
use apollo_storage::dto::{DeletedTask, TaskInput, Update};
use apollo_storage::testing::{StorageTestExt, SurrealScratch};
use apollo_storage::{Delivery, Fence, Finish, Finished};

use super::deletes::rows_of;
use super::judge_reads::done;
use super::judges::{
    assert_unfinished, claimed_judge, claimed_judge_with, copy, create_judge, create_source,
    finish, judge_task, judged, judgement, new_judge, plant, source_ref, stored_hashes,
    stored_judgements, stored_refs, subject, task_and_changes, task_ids,
};
use super::results::{TOKEN, field_slot, lease, slot};
use super::samples::sample;
use super::tasks::plant_json;
use super::{Backend, Raw, on_every_backend};

pub(super) fn hash_of(text: &str) -> String {
    let hashes = TextOutput::still(text).content_hashes();
    hashes.into_iter().next().unwrap()
}

/// A finished screen of the text `text`.
pub(super) fn screened(text: &str) -> Update {
    Update {
        content_hash: Some(hash_of(text)),
        ..done(
            "nsfw",
            Value::Classification(Classification::new(vec![Prediction::new(1, "nsfw", 0.5)])),
        )
    }
}

/// Stores a cache entry of `text`'s content, and a URL hint pointing at it.
pub(super) async fn cache_text(backend: &Backend, id: &str, text: &str) {
    let hash = hash_of(text);
    let output = Value::Classification(Classification::default());
    let fence = Fence::Unchecked;
    let store = &backend.store;
    let entry = store.cache_store(id, &hash, "nsfw", "main", &output, fence);
    assert!(entry.await.unwrap());
    let url = format!("url-of-{id}-{}", text.len());
    let hint = store.url_cache_store(id, &url, "nsfw", "main", &hash, fence);
    assert!(hint.await.unwrap());
}

async fn text_is_cached(backend: &Backend, text: &str) -> bool {
    backend
        .store
        .cache_lookup(&hash_of(text), "nsfw", "main", 0)
        .await
        .unwrap()
        .is_some()
}

/// The columns of the task `id`'s row that hold something.
pub(super) async fn set_columns(backend: &Backend, id: &str) -> BTreeSet<String> {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            let columns: Vec<String> =
                sqlx::query_scalar("SELECT name FROM pragma_table_info('tasks')")
                    .fetch_all(pool)
                    .await
                    .unwrap();
            let mut set = BTreeSet::new();
            for column in columns {
                let holds: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT {column} IS NOT NULL FROM tasks WHERE id = ?"
                )))
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap();
                if holds {
                    set.insert(column);
                }
            }
            set
        }
        Raw::Surreal { client, .. } => client
            .query("RETURN object::keys(type::record('tasks', $id).*)")
            .bind(("id", id.to_string()))
            .await
            .unwrap()
            .take::<Vec<String>>(0)
            .unwrap()
            .into_iter()
            .collect(),
    }
}

#[tokio::test]
async fn a_deleted_judge_leaves_the_kept_columns_and_nothing_of_what_the_caller_sent() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        let texts = ["s3cret bio", "s3cret post", "s3cret copied text"];
        let mut about = subject(&["s1"]);
        about.fields[0].text = texts[0].into();
        about.parts[0].content = PartContent::Text(texts[1].into());
        about
            .attributes
            .insert("town".into(), AttributeValue::Text("s3cret town".into()));
        let task = Task {
            owner: Some("alice".into()),
            request_id: Some("r1".into()),
            request_hash: Some("keyed".into()),
            metadata: BTreeMap::from([("note".into(), "s3cret note".into())]),
            ..judge_task("j1")
        };
        let input = TaskInput {
            input: about.into(),
            passthrough: BTreeMap::from([("trace".into(), "s3cret trace".into())]),
        };
        let mut source = source_ref(1, "s1");
        source.copy.as_mut().unwrap().text = Some(CopiedText {
            text: texts[2].into(),
            injection: None,
        });
        let judge = new_judge(vec![source]);
        store
            .create_task(
                &task,
                &input,
                Some(&judge),
                Some(&lease(TOKEN)),
                Some("node-a"),
            )
            .await
            .unwrap();
        let screens = [
            (field_slot(0, "nsfw"), screened(texts[0])),
            (slot(0, "nsfw"), screened(texts[1])),
            (
                slot(1, "ocr"),
                done("ocr", Value::Text(TextOutput::still(texts[2]))),
            ),
        ];
        let fence = Fence::Claim(TOKEN);
        assert!(store.write_batch("j1", fence, &screens).await.unwrap());
        let scan = slot(1, "ocr");
        let samples = [sample(0, 0.0, 0.0, 0.5)];
        assert!(
            store
                .append_samples("j1", &scan, "mr1-a", &samples, fence)
                .await
                .unwrap()
        );
        for text in texts {
            cache_text(&backend, "j1", text).await;
        }
        let failed = Finish {
            error: Some(TaskError::fetch("s3cret error")),
            threshold_version: Some(7),
            judgement: Some(judgement("s3cret tier")),
            ..Finish::new(TaskState::Failed)
        };
        assert_eq!(finish(&backend, "j1", &failed).await, Finished::Written);
        assert_eq!(rows_of(&backend, "j1").await, [1, 3, 1, 1, 1, 1], "{name}");
        let before = store.get_task("j1").await.unwrap().unwrap();
        let hashes = texts.map(hash_of);
        let dump = format!("{:?}", backend.dump().await);
        for sent in [
            "s3cret bio", "s3cret post", "s3cret copied text", "s3cret town", "s3cret note",
            "s3cret trace", "s3cret error", "s3cret tier",
        ]
        .into_iter()
        .chain(hashes.iter().map(String::as_str))
        {
            assert!(dump.contains(sent), "{name}: `{sent}` was never stored");
        }

        let deleted = store.delete_task("j1").await.unwrap().unwrap();
        let expected = DeletedTask {
            deleted_now: true,
            uploads: Vec::new(),
            cache_entries: 6,
        };
        assert_eq!(deleted, expected, "{name}");
        assert_eq!(rows_of(&backend, "j1").await, [0; 6], "{name}");
        let tomb = store.get_task("j1").await.unwrap().unwrap();
        let kept = Task {
            state: TaskState::Deleted,
            metadata: BTreeMap::new(),
            error: None,
            threshold_version: None,
            deadline_at: None,
            finished_at: None,
            updated_at: tomb.updated_at,
            ..before
        };
        assert_eq!(tomb, kept, "{name}");
        assert_eq!(tomb.request_hash.as_deref(), Some("keyed"), "{name}");
        assert_eq!(
            stored_hashes(&backend, "j1").await,
            (
                Some(judge.subject_key_hash.as_str().to_string()),
                Some(judge.secret_id.as_str().to_string())
            ),
            "{name}"
        );
        let mut columns = BTreeSet::from(
            [
                "id", "kind", "owner", "state", "created_at", "updated_at", "judge", "class",
                "revision", "profile", "attempts", "request_id", "request_hash",
                "subject_key_hash", "secret_id", "cancel_requested", "changes",
            ]
            .map(String::from),
        );
        if matches!(backend.raw, Raw::Surreal { .. }) {
            columns.extend(["key", "create_nonce", "touch"].map(String::from));
        }
        assert_eq!(set_columns(&backend, "j1").await, columns, "{name}");

        let dump = format!("{:?}", backend.dump().await);
        for sent in hashes.iter().map(String::as_str).chain(["s3cret"]) {
            assert!(!dump.contains(sent), "{name}: `{sent}` is left in {dump}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_delete_removes_the_cache_of_a_subjects_texts_also_after_their_screens_are_cleared() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        // The texts of `subject`, and another one.
        let texts = ["a \"quoted\" bio\n", "a post"];
        claimed_judge(&backend, "j1").await;
        let fence = Fence::Claim(TOKEN);
        let screens = [
            (field_slot(0, "nsfw"), screened(texts[0])),
            (slot(0, "nsfw"), screened(texts[1])),
        ];
        assert!(store.write_batch("j1", fence, &screens).await.unwrap());
        for text in texts.into_iter().chain(["another text"]) {
            cache_text(&backend, "j1", text).await;
        }
        let units = [Unit::Field(0), Unit::Part(0)];
        assert!(store.clear_results("j1", fence, &units).await.unwrap());
        assert_eq!(store.results("j1").await.unwrap(), [], "{name}");
        assert!(store.request_cancel("j1").await.unwrap());
        let cancelled = Finish::new(TaskState::Cancelled);
        assert_eq!(finish(&backend, "j1", &cancelled).await, Finished::Written);

        let deleted = store.delete_task("j1").await.unwrap().unwrap();
        assert_eq!(deleted.cache_entries, 4, "{name}");
        for text in texts {
            assert!(!text_is_cached(&backend, text).await, "{name}: {text}");
        }
        assert!(text_is_cached(&backend, "another text").await, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_judge_whose_subject_cannot_be_read_is_deleted_with_the_hashes_its_results_hold() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        claimed_judge(&backend, "j1").await;
        let screens = [(slot(0, "nsfw"), screened("a post"))];
        let fence = Fence::Claim(TOKEN);
        assert!(store.write_batch("j1", fence, &screens).await.unwrap());
        cache_text(&backend, "j1", "a post").await;
        let broken = r#"{"Subject":{"fields":"s3cret"}}"#;
        plant_json(
            &backend, "task_inputs", "task_id", "j1", "spec_json", broken,
        )
        .await;

        let deleted = store.delete_task("j1").await.unwrap().unwrap();
        assert!(deleted.deleted_now, "{name}");
        assert_eq!(deleted.cache_entries, 2, "{name}");
        assert_eq!(rows_of(&backend, "j1").await, [0; 6], "{name}");
    })
    .await;
}

#[tokio::test]
async fn deleting_a_source_takes_its_copy_from_every_judge_and_changes_nothing_else_of_them() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        create_source(store, "gone").await;
        create_source(store, "stays").await;
        for id in ["finished", "running"] {
            let refs = vec![
                source_ref(1, "gone"),
                source_ref(2, "stays"),
                source_ref(3, "gone"),
            ];
            claimed_judge_with(&backend, id, refs).await;
        }
        let using = |copies| Finish {
            copies: Some(copies),
            ..judged("high")
        };
        assert_eq!(
            finish(&backend, "finished", &using(3)).await,
            Finished::Written
        );
        // Long ago, so a write of the time now would show.
        for id in ["finished", "running"] {
            plant(&backend, id, "updated_at", 5).await;
        }
        let finished = task_and_changes(&backend, "finished").await;
        let running = task_and_changes(&backend, "running").await;
        let judgements = stored_judgements(&backend, "finished").await;

        assert!(
            store
                .delete_task("gone")
                .await
                .unwrap()
                .unwrap()
                .deleted_now
        );
        for id in ["finished", "running"] {
            assert_eq!(
                stored_refs(&backend, id).await,
                [
                    (1, "gone".to_string(), None),
                    (2, "stays".to_string(), Some(copy())),
                    (3, "gone".to_string(), None),
                ],
                "{name}: {id}"
            );
        }
        assert_eq!(task_and_changes(&backend, "finished").await, finished);
        assert_eq!(stored_judgements(&backend, "finished").await, judgements);
        assert_eq!(
            finish(&backend, "running", &using(3)).await,
            Finished::CopyGone,
            "{name}"
        );
        assert_unfinished(&backend, "running", &running).await;
        assert_eq!(
            finish(&backend, "running", &using(1)).await,
            Finished::Written,
            "{name}"
        );
        assert_eq!(
            store.delete_task("gone").await.unwrap(),
            Some(DeletedTask::default()),
            "{name}"
        );
    })
    .await;
}

/// Each transaction that wrote the judge and its copy is held open while the
/// source is deleted, so the two overlap for certain. Whichever of them has to
/// give way, no copy is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn surreal_a_source_deleted_inside_an_open_create_or_finish_of_its_judge_leaves_no_copy() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let backend = Backend::surreal(&scratch);
            let store = &*backend.store;
            for source in ["created", "finished"] {
                create_source(store, source).await;
            }
            claimed_judge_with(&backend, "j2", vec![source_ref(1, "finished")]).await;
            for (source, judge, writes) in [
                (
                    "created",
                    "j1",
                    "UPDATE tasks:created SET touch = rand::uuid() RETURN NONE;
                     CREATE task_refs:['j1', 1] SET task_id = 'j1', part = 1,
                         source_id = 'created', copy_json = '{}' RETURN NONE;",
                ),
                (
                    "finished",
                    "j2",
                    "UPDATE task_refs:['j2', 1] SET touch = rand::uuid() RETURN NONE;
                     UPDATE tasks:j2 SET state = 'completed' RETURN NONE;",
                ),
            ] {
                let held_open = async {
                    scratch
                        .client()
                        .query(format!(
                            "BEGIN TRANSACTION; {writes} SLEEP 1s; COMMIT TRANSACTION;"
                        ))
                        .await
                        .and_then(surrealdb::IndexedResults::check)
                };
                let delete = async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    store.delete_task(source).await
                };
                let (other, deleted) = tokio::join!(held_open, delete);
                assert!(deleted.unwrap().unwrap().deleted_now, "{source}");
                let refs = stored_refs(&backend, judge).await;
                assert!(
                    refs.iter().all(|(_, _, copy)| copy.is_none()),
                    "{source}: {other:?}, {refs:?}"
                );
            }
        })
        .await;
}

#[tokio::test]
async fn a_tombstone_left_with_a_judgement_a_ref_or_a_foreign_copy_is_completed_by_a_repeat() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        create_judge(store, "holder", Vec::new()).await;
        for (id, sqlite, surreal) in [
            (
                "judgement",
                "INSERT INTO judgements (task_id, judgement_json, created_at)
                 VALUES ('judgement', '{}', 0)",
                "CREATE judgements:judgement SET task_id = 'judgement', judgement_json = '{}',
                     created_at = 0",
            ),
            (
                "ref",
                "INSERT INTO task_refs (task_id, part, source_id) VALUES ('ref', 0, 's1')",
                "CREATE task_refs:['ref', 0] SET task_id = 'ref', part = 0, source_id = 's1'",
            ),
            (
                "copied",
                "INSERT INTO task_refs (task_id, part, source_id, copy_json)
                 VALUES ('holder', 0, 'copied', '{}')",
                "CREATE task_refs:['holder', 0] SET task_id = 'holder', part = 0,
                     source_id = 'copied', copy_json = '{}'",
            ),
        ] {
            create_judge(store, id, Vec::new()).await;
            assert!(store.delete_task(id).await.unwrap().unwrap().deleted_now);
            plant(&backend, id, "updated_at", 5).await;
            let tomb = store.get_task(id).await.unwrap().unwrap();
            backend.execute(sqlite, surreal).await;

            let again = store.delete_task(id).await.unwrap().unwrap();
            assert!(again.deleted_now, "{name}: {id}");
            assert_eq!(rows_of(&backend, id).await, [0; 6], "{name}: {id}");
            let copies = stored_refs(&backend, "holder").await;
            assert!(copies.iter().all(|(_, _, copy)| copy.is_none()), "{name}");
            let dump = backend.dump().await;
            assert_eq!(
                store.delete_task(id).await.unwrap(),
                Some(DeletedTask::default()),
                "{name}: {id}"
            );
            assert_eq!(backend.dump().await, dump, "{name}: {id}");
            assert_eq!(store.get_task(id).await.unwrap(), Some(tomb), "{name}");
        }
    })
    .await;
}

#[tokio::test]
async fn retention_removes_a_judge_whole_and_leaves_the_copies_of_an_expired_source() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        create_source(store, "expired").await;
        for id in ["old", "new"] {
            claimed_judge_with(&backend, id, vec![source_ref(1, "expired")]).await;
        }
        assert_eq!(
            finish(&backend, "old", &judged("high")).await,
            Finished::Written
        );
        let ended = store
            .finish_plain(
                "expired",
                TaskState::Completed,
                None,
                Fence::Unchecked,
                Delivery::Off,
            )
            .await;
        assert_eq!(ended, Finished::Written);
        assert_eq!(rows_of(&backend, "old").await, [1, 0, 0, 1, 1, 1], "{name}");

        let later = std::time::SystemTime::now().unix_secs() + 10;
        assert_eq!(store.purge_finished_before(later).await.unwrap(), 2);
        assert_eq!(task_ids(&backend).await, ["new"], "{name}");
        for id in ["old", "expired"] {
            assert_eq!(rows_of(&backend, id).await, [0; 6], "{name}: {id}");
        }
        assert_eq!(
            stored_refs(&backend, "new").await,
            [(1, "expired".to_string(), Some(copy()))],
            "{name}"
        );
        let using_it = Finish {
            copies: Some(1),
            ..judged("high")
        };
        assert_eq!(
            finish(&backend, "new", &using_it).await,
            Finished::Written,
            "{name}"
        );
    })
    .await;
}
