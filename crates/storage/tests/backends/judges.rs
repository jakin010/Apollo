//! Judge tasks: what a create stores beside the task and its input, what a
//! finish stores beside the state, and which tasks an instance with judges is
//! offered.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use apollo_domain::judgement::{
    Coverage, DecidingEvidence, JudgedLabel, JudgedSet, Judgement, SetAbout, SetKind, UnitRef,
};
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::subject::{
    AttributeValue, CopiedReading, CopiedResult, PartContent, ReadState, SourceCopy, Subject,
    SubjectField, SubjectPart,
};
use apollo_domain::task::{Input, MediaKind, RunProfile, Task, TaskKind, WorkClass};
use apollo_domain::{SystemTimeExt, TaskState};
use apollo_storage::dto::{NewJudge, TaskInput, TaskQuery, TaskRef};
use apollo_storage::store::Storage;
use apollo_storage::testing::{StorageTestExt, SurrealScratch};
use apollo_storage::{
    ClaimMode, ClaimQuery, Claimable, Delivery, Fence, Finish, Finished, StorageError,
};

use super::leases::expire;
use super::outbox::outbox_rows;
use super::results::{TOKEN, changes, lease, refuse};
use super::{Backend, Raw, on_every_backend};

const HOUR: Duration = Duration::from_secs(3600);

pub(super) fn classify(id: &str) -> Task {
    Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None)
}

pub(super) fn judge_task(id: &str) -> Task {
    Task {
        judge: Some("spam".parse().unwrap()),
        class: WorkClass::Bulk,
        ..Task::new(id, TaskKind::Judge, "policy-1", RunProfile::Normal, None)
    }
}

/// A field, a text part, a part per source and attributes of every type.
pub(super) fn subject(sources: &[&str]) -> Subject {
    let mut parts = vec![SubjectPart {
        id: "post-1".parse().unwrap(),
        role: "post".into(),
        parent: None,
        created_at: Some(1_700_000_000),
        content: PartContent::Text("a post".into()),
    }];
    parts.extend(sources.iter().map(|source| SubjectPart {
        id: format!("photo-{source}").parse().unwrap(),
        role: "photo".into(),
        parent: Some("post-1".parse().unwrap()),
        created_at: None,
        content: PartContent::Source((*source).to_string()),
    }));
    Subject {
        fields: vec![SubjectField {
            name: "bio".parse().unwrap(),
            text: "a \"quoted\" bio\n".into(),
        }],
        parts,
        attributes: BTreeMap::from([
            ("age".into(), AttributeValue::Integer(-3)),
            (
                "ratio".into(),
                AttributeValue::Number(0.999_999_999_999_999_9),
            ),
            ("sum".into(), AttributeValue::Number(0.1 + 0.2)),
            ("verified".into(), AttributeValue::Boolean(true)),
            ("city".into(), AttributeValue::Text("Oslo".into())),
        ]),
    }
}

pub(super) fn copy() -> SourceCopy {
    SourceCopy {
        kind: MediaKind::Image,
        results: vec![CopiedResult {
            model: "nsfw".parse().unwrap(),
            from: None,
            state: ReadState::Fresh,
            mr1: Some("mr1-a".into()),
            stopped_by: None,
            readings: vec![CopiedReading {
                probe: 0,
                score: 0.75,
                partial: false,
                start: None,
                end: None,
            }],
        }],
        labels: Vec::new(),
        text: None,
    }
}

pub(super) fn source_ref(part: u32, source_id: &str) -> TaskRef {
    TaskRef {
        part,
        source_id: source_id.into(),
        copy: Some(copy()),
    }
}

pub(super) fn new_judge(refs: Vec<TaskRef>) -> NewJudge {
    let secret = SubjectSecret::for_try();
    NewJudge {
        subject_key_hash: secret.subject_key_hash("user-1"),
        secret_id: secret.id().clone(),
        deadline: HOUR,
        refs,
    }
}

pub(super) async fn create_judge(store: &dyn Storage, id: &str, refs: Vec<TaskRef>) {
    store
        .create_task(
            &judge_task(id),
            &TaskInput::new(subject(&[])),
            Some(&new_judge(refs)),
            None,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("creating the judge `{id}`: {e}"));
}

/// A stored Classify task a judge can refer to.
pub(super) async fn create_source(store: &dyn Storage, id: &str) {
    store
        .create_plain(&classify(id), Input::Text("t".into()), None)
        .await;
}

/// The refs stored for the task `id`, in part order: part, source and copy.
pub(super) async fn stored_refs(
    backend: &Backend, id: &str,
) -> Vec<(i64, String, Option<SourceCopy>)> {
    let rows: Vec<(i64, String, Option<String>)> = match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_as(
            "SELECT part, source_id, copy_json FROM task_refs WHERE task_id = ? ORDER BY part",
        )
        .bind(id)
        .fetch_all(pool)
        .await
        .unwrap(),
        Raw::Surreal { client, .. } => {
            let mut response = client
                .query("SELECT VALUE part FROM task_refs WHERE task_id = $id ORDER BY part")
                .query(
                    "(SELECT source_id, part FROM task_refs WHERE task_id = $id
                      ORDER BY part).source_id",
                )
                .query(
                    "(SELECT copy_json ?? '' AS copy, part FROM task_refs WHERE task_id = $id
                      ORDER BY part).copy",
                )
                .bind(("id", id.to_string()))
                .await
                .unwrap();
            let parts: Vec<i64> = response.take(0).unwrap();
            let sources: Vec<String> = response.take(1).unwrap();
            let copies: Vec<String> = response.take(2).unwrap();
            parts
                .into_iter()
                .zip(sources)
                .zip(copies)
                .map(|((part, source), copy)| (part, source, Some(copy).filter(|c| !c.is_empty())))
                .collect()
        }
    };
    rows.into_iter()
        .map(|(part, source, copy)| {
            let copy = copy.map(|json| serde_json::from_str(&json).unwrap());
            (part, source, copy)
        })
        .collect()
}

/// The keyed hash and the secret's id in the task `id`'s row.
pub(super) async fn stored_hashes(backend: &Backend, id: &str) -> (Option<String>, Option<String>) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query_as("SELECT subject_key_hash, secret_id FROM tasks WHERE id = ?")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap()
        }
        Raw::Surreal { client, .. } => {
            let mut response = client
                .query("SELECT VALUE subject_key_hash FROM ONLY type::record('tasks', $id)")
                .query("SELECT VALUE secret_id FROM ONLY type::record('tasks', $id)")
                .bind(("id", id.to_string()))
                .await
                .unwrap();
            (response.take(0).unwrap(), response.take(1).unwrap())
        }
    }
}

/// How long until the task `id`'s deadline on the database's clock, in
/// milliseconds; `None` without a deadline.
async fn deadline_in(backend: &Backend, id: &str) -> Option<i64> {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_scalar(
            "SELECT deadline_at - CAST(unixepoch('subsec') * 1000 AS INTEGER)
             FROM tasks WHERE id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap(),
        Raw::Surreal { client, .. } => client
            .query(
                "LET $at = type::record('tasks', $id).deadline_at;
                 IF $at = NONE { NONE } ELSE { time::millis($at) - time::millis(time::now()) }",
            )
            .bind(("id", id.to_string()))
            .await
            .unwrap()
            .take(1)
            .unwrap(),
    }
}

/// Sets an integer column of the task `id`, `deadline_at` in milliseconds.
pub(super) async fn plant(backend: &Backend, id: &str, column: &str, value: i64) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            let planted = sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE tasks SET {column} = ? WHERE id = ?"
            )))
            .bind(value)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
            assert_eq!(planted.rows_affected(), 1);
        }
        Raw::Surreal { client, .. } => {
            let value = if column == "deadline_at" {
                format!("time::from_millis({value})")
            } else {
                value.to_string()
            };
            let planted: Vec<String> = client
                .query(format!(
                    "UPDATE type::record('tasks', $id) SET {column} = {value} RETURN VALUE key"
                ))
                .bind(("id", id.to_string()))
                .await
                .unwrap()
                .take(0)
                .unwrap();
            assert_eq!(planted, [id]);
        }
    }
}

/// Removes the source's copy from every judge, as a delete of it does; the
/// source needn't be stored.
async fn clear_copies(backend: &Backend, source_id: &str) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query("UPDATE task_refs SET copy_json = NULL WHERE source_id = ?")
                .bind(source_id)
                .execute(pool)
                .await
                .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query("UPDATE task_refs SET copy_json = NONE WHERE source_id = $id RETURN NONE")
                .bind(("id", source_id.to_string()))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

/// The ids of every stored task, tombstones included.
pub(super) async fn task_ids(backend: &Backend) -> Vec<String> {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_scalar("SELECT id FROM tasks ORDER BY id")
            .fetch_all(pool)
            .await
            .unwrap(),
        Raw::Surreal { client, .. } => client
            .query("RETURN array::sort((SELECT VALUE record::id(id) FROM tasks))")
            .await
            .unwrap()
            .take(0)
            .unwrap(),
    }
}

/// Runs both at once; which one starts first, and by how much, changes by
/// round.
pub(super) async fn race<A, B>(
    round: u64, a: impl Future<Output = A>, b: impl Future<Output = B>,
) -> (A, B) {
    let (a_after, b_after) = match round % 3 {
        0 => (0, 0),
        1 => (0, round * 20),
        _ => (round * 20, 0),
    };
    tokio::join!(
        async {
            tokio::time::sleep(Duration::from_micros(a_after)).await;
            a.await
        },
        async {
            tokio::time::sleep(Duration::from_micros(b_after)).await;
            b.await
        }
    )
}

#[tokio::test]
async fn a_judge_task_reads_back_whole_with_its_refs() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create_source(store, "s1").await;
        create_source(store, "s2").await;
        let task = Task {
            owner: Some("alice".into()),
            request_id: Some("r1".into()),
            request_hash: Some("keyed".into()),
            metadata: BTreeMap::from([("customer".into(), "42".into())]),
            ..judge_task("j1")
        };
        let input = TaskInput {
            input: subject(&["s1", "s2"]).into(),
            passthrough: BTreeMap::from([("trace".into(), "x-1".into())]),
        };
        let judge = new_judge(vec![source_ref(1, "s1"), source_ref(2, "s2")]);
        store
            .create_task(&task, &input, Some(&judge), None, None)
            .await
            .unwrap();

        let read = store.get_task("j1").await.unwrap().unwrap();
        assert!(read.deadline_at.is_some(), "{}", backend.name);
        let expected = Task {
            deadline_at: read.deadline_at,
            created_at: read.created_at,
            updated_at: read.updated_at,
            ..task
        };
        assert_eq!(read, expected, "{}", backend.name);
        let listed = store
            .list_tasks(&TaskQuery {
                owner: Some(Some("alice".into())),
                states: Vec::new(),
                created_after: None,
                created_before: None,
                limit: 10,
                after: None,
            })
            .await
            .unwrap();
        assert_eq!(listed.tasks, [expected], "{}", backend.name);
        assert_eq!(
            store.task_input("j1").await.unwrap(),
            Some(input),
            "{}",
            backend.name
        );
        assert_eq!(
            stored_refs(&backend, "j1").await,
            [
                (1, "s1".to_string(), Some(copy())),
                (2, "s2".to_string(), Some(copy()))
            ],
            "{}",
            backend.name
        );
        assert_eq!(
            stored_hashes(&backend, "j1").await,
            (
                Some(judge.subject_key_hash.as_str().to_string()),
                Some(judge.secret_id.as_str().to_string())
            ),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_classify_task_keeps_its_class_and_has_nothing_of_a_judge() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        for class in [WorkClass::Interactive, WorkClass::Bulk] {
            let task = Task {
                class,
                // The create sets it on the database's clock.
                deadline_at: Some(7),
                ..classify(class.as_str())
            };
            store
                .create_plain(&task, Input::Text("t".into()), None)
                .await;
            let read = store.get_task(&task.id).await.unwrap().unwrap();
            assert_eq!(read.class, class, "{}", backend.name);
            assert_eq!(read.judge, None, "{}", backend.name);
            assert_ne!(read.deadline_at, Some(7), "{}", backend.name);
            assert!(deadline_in(&backend, &task.id).await.is_some());
            assert_eq!(stored_hashes(&backend, &task.id).await, (None, None));
            assert_eq!(stored_refs(&backend, &task.id).await, []);
        }
    })
    .await;
}

#[tokio::test]
async fn a_deadline_counts_from_the_create_on_the_databases_clock() {
    on_every_backend(|backend| async move {
        create_judge(&*backend.store, "j1", Vec::new()).await;
        let left = deadline_in(&backend, "j1").await.unwrap();
        let hour = HOUR.as_millis() as i64;
        assert!(
            (hour - 1000..=hour).contains(&left),
            "{} {left}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_stored_deadline_reads_back_as_the_nearest_second() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create_judge(store, "j1", Vec::new()).await;
        for (ms, secs) in [
            (1_800_000_000_000, 1_800_000_000),
            (1_800_000_000_400, 1_800_000_000),
            (1_800_000_000_600, 1_800_000_001),
        ] {
            plant(&backend, "j1", "deadline_at", ms).await;
            let read = store.get_task("j1").await.unwrap().unwrap();
            assert_eq!(read.deadline_at, Some(secs), "{} {ms}", backend.name);
        }
    })
    .await;
}

#[tokio::test]
async fn a_deleted_source_leaves_a_ref_without_a_copy_and_an_expired_one_keeps_it() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create_source(store, "expired").await;
        assert_eq!(
            store
                .finish_plain(
                    "expired",
                    TaskState::Completed,
                    None,
                    Fence::Unchecked,
                    Delivery::Off
                )
                .await,
            Finished::Written
        );
        let later = std::time::SystemTime::now().unix_secs() + 10;
        assert_eq!(store.purge_finished_before(later).await.unwrap(), 1);
        create_source(store, "deleted").await;
        store.delete_task("deleted").await.unwrap().unwrap();
        create_source(store, "live").await;
        plant(&backend, "live", "updated_at", 5).await;
        let deleted = store.get_task("deleted").await.unwrap();

        create_judge(
            store,
            "j1",
            vec![
                source_ref(0, "live"),
                source_ref(1, "deleted"),
                source_ref(2, "expired"),
                source_ref(3, "never-stored"),
                // Two parts may refer to one source.
                source_ref(4, "deleted"),
                source_ref(5, "live"),
                TaskRef {
                    copy: None,
                    ..source_ref(6, "live")
                },
            ],
        )
        .await;
        let kept = |part: i64, source: &str| (part, source.to_string(), Some(copy()));
        let gone = |part: i64, source: &str| (part, source.to_string(), None);
        assert_eq!(
            stored_refs(&backend, "j1").await,
            [
                kept(0, "live"),
                gone(1, "deleted"),
                kept(2, "expired"),
                kept(3, "never-stored"),
                gone(4, "deleted"),
                kept(5, "live"),
                gone(6, "live"),
            ],
            "{}",
            backend.name
        );
        assert_eq!(
            task_ids(&backend).await,
            ["deleted", "j1", "live"],
            "{}: a ref creates no task",
            backend.name
        );
        let live = store.get_task("live").await.unwrap().unwrap();
        assert_eq!(live.updated_at, 5, "{}", backend.name);
        assert_eq!(store.get_task("deleted").await.unwrap(), deleted);
    })
    .await;
}

#[tokio::test]
async fn a_create_whose_refs_fail_leaves_no_task_and_its_request_id_free() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create_source(store, "s1").await;
        let task = Task {
            request_id: Some("r1".into()),
            ..judge_task("j1")
        };
        let input = TaskInput::new(subject(&[]));
        // The second ref takes the first one's key.
        let twice = new_judge(vec![source_ref(0, "s1"), source_ref(0, "s1")]);
        let error = store
            .create_task(&task, &input, Some(&twice), None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, StorageError::Db(_) | StorageError::Surreal(_)),
            "{}: {error}",
            backend.name
        );
        assert_eq!(store.get_task("j1").await.unwrap(), None);
        assert_eq!(store.task_input("j1").await.unwrap(), None);
        assert_eq!(stored_refs(&backend, "j1").await, []);

        let once = new_judge(vec![source_ref(0, "s1")]);
        let again = Task {
            id: "j2".into(),
            ..task
        };
        store
            .create_task(&again, &input, Some(&once), None, None)
            .await
            .unwrap();
        assert_eq!(stored_refs(&backend, "j2").await.len(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_racing_the_delete_of_its_source_never_ends_with_a_copy() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        for round in 0..150u64 {
            let source = format!("s{round}");
            let judge = format!("j{round}");
            create_source(store, &source).await;
            race(
                round,
                create_judge(store, &judge, vec![source_ref(0, &source)]),
                async { store.delete_task(&source).await.unwrap().unwrap() },
            )
            .await;
            assert_eq!(
                stored_refs(&backend, &judge).await,
                [(0, source, None)],
                "{} round {round}",
                backend.name
            );
        }
    })
    .await;
}

/// The delete's transaction is held open while the create runs, so the two
/// overlap for certain: one of them must conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn surreal_a_create_inside_a_sources_open_delete_keeps_no_copy_of_a_deleted_source() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let backend = Backend::surreal(&scratch);
            let store = &*backend.store;
            create_source(store, "s1").await;
            let delete = async {
                scratch
                    .client()
                    .query(
                        "BEGIN TRANSACTION;
                         UPDATE tasks:s1 SET state = 'deleted' RETURN NONE;
                         SLEEP 1s;
                         COMMIT TRANSACTION;",
                    )
                    .await
                    .and_then(surrealdb::IndexedResults::check)
            };
            let create = async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                create_judge(store, "j1", vec![source_ref(0, "s1")]).await;
            };
            let (deleted, ()) = tokio::join!(delete, create);
            let refs = stored_refs(&backend, "j1").await;
            assert_eq!(
                deleted.is_ok(),
                refs[0].2.is_none(),
                "deleted: {deleted:?}, refs: {refs:?}"
            );
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn judges_over_the_same_300_sources_created_at_once_all_land() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        let sources: Vec<String> = (0..300).map(|i| format!("s{i}")).collect();
        futures::future::join_all(sources.iter().map(|id| create_source(store, id))).await;
        let refs: Vec<TaskRef> = (0..)
            .zip(&sources)
            .map(|(i, id)| source_ref(i, id))
            .collect();
        for round in 0..10 {
            let ids = [format!("a{round}"), format!("b{round}")];
            tokio::join!(
                create_judge(store, &ids[0], refs.clone()),
                create_judge(store, &ids[1], refs.clone())
            );
            for id in ids {
                let stored = stored_refs(&backend, &id).await;
                assert_eq!(stored.len(), 300, "{} {id}", backend.name);
                assert!(stored.iter().all(|(_, _, copy)| copy.is_some()));
            }
        }
    })
    .await;
}

/// A judge task `id` claimed as [`TOKEN`], over the sources `s0`, `s1` and
/// `s2`, which aren't stored. It has the copies of the first two.
pub(super) async fn claimed_judge(backend: &Backend, id: &str) {
    let refs = vec![
        source_ref(1, "s0"),
        source_ref(2, "s1"),
        TaskRef {
            copy: None,
            ..source_ref(3, "s2")
        },
    ];
    claimed_judge_with(backend, id, refs).await;
}

/// A judge task `id` claimed as [`TOKEN`], with these refs.
pub(super) async fn claimed_judge_with(backend: &Backend, id: &str, refs: Vec<TaskRef>) {
    let sources: Vec<&str> = refs.iter().map(|r| r.source_id.as_str()).collect();
    backend
        .store
        .create_task(
            &judge_task(id),
            &TaskInput::new(subject(&sources)),
            Some(&new_judge(refs)),
            Some(&lease(TOKEN)),
            None,
        )
        .await
        .unwrap();
    backend.store.hold_plain(id, Fence::Claim(TOKEN)).await;
}

/// A judgement that reached `tier`, with numbers no short decimal gives.
pub(super) fn judgement(tier: &str) -> Judgement {
    Judgement {
        sets: vec![JudgedSet {
            id: "harm".into(),
            kind: SetKind::Multi,
            about: SetAbout::Content,
            labels: vec![JudgedLabel {
                id: "sexual".into(),
                score: Some(0.7),
                triggered: true,
                provisional: false,
                abstained: None,
                floor_hit: false,
                partial: false,
                evidence: Some(DecidingEvidence {
                    unit: UnitRef::Part("photo-s0".parse().unwrap()),
                    model: "nsfw".parse().unwrap(),
                    label: "porn".into(),
                    partial: false,
                }),
                audited: true,
                margin: Some(0.1 + 0.2),
                audit_probability: Some(1.0 / 3.0),
            }],
            abstained: None,
        }],
        review: Vec::new(),
        tier: Some(tier.into()),
        low_coverage: false,
        coverage: Coverage::default(),
        policy_revision: "policy-1".into(),
        model_revision: None,
        judge_revision: None,
        secret_id: SubjectSecret::for_try().id().clone(),
    }
}

/// A completed finish with the judgement `tier`.
pub(super) fn judged(tier: &str) -> Finish {
    Finish {
        judgement: Some(judgement(tier)),
        ..Finish::new(TaskState::Completed)
    }
}

/// Finishes the task `id` under [`TOKEN`], its event pending.
pub(super) async fn finish(backend: &Backend, id: &str, finish: &Finish) -> Finished {
    backend
        .store
        .finish_task(
            id,
            Fence::Claim(TOKEN),
            Delivery::Open { target: None },
            finish,
        )
        .await
        .unwrap_or_else(|e| panic!("{}: finishing `{id}`: {e}", backend.name))
}

/// The JSON of the judgements stored for the task `id`.
pub(super) async fn stored_judgements(backend: &Backend, id: &str) -> Vec<String> {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query_scalar("SELECT judgement_json FROM judgements WHERE task_id = ?")
                .bind(id)
                .fetch_all(pool)
                .await
                .unwrap()
        }
        Raw::Surreal { client, .. } => client
            .query("SELECT VALUE judgement_json FROM judgements WHERE task_id = $id")
            .bind(("id", id.to_string()))
            .await
            .unwrap()
            .take(0)
            .unwrap(),
    }
}

async fn cancel_requested(backend: &Backend, id: &str) -> bool {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query_scalar("SELECT cancel_requested FROM tasks WHERE id = ?")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap()
        }
        Raw::Surreal { client, .. } => client
            .query("RETURN type::record('tasks', $id).cancel_requested")
            .bind(("id", id.to_string()))
            .await
            .unwrap()
            .take::<Option<bool>>(0)
            .unwrap()
            .unwrap(),
    }
}

/// Asserts that the task `id` is as `before`, with no judgement and no event.
pub(super) async fn assert_unfinished(backend: &Backend, id: &str, before: &(Task, (i64, i64))) {
    let name = backend.name;
    assert_eq!(before.0.state, TaskState::Processing, "{name}: {id}");
    assert_eq!(&task_and_changes(backend, id).await, before, "{name}: {id}");
    assert_eq!(
        stored_judgements(backend, id).await,
        [""; 0],
        "{name}: {id}"
    );
    assert_eq!(outbox_rows(backend, id).await, [], "{name}: {id}");
}

pub(super) async fn task_and_changes(backend: &Backend, id: &str) -> (Task, (i64, i64)) {
    let task = backend.store.get_task(id).await.unwrap().unwrap();
    (task, changes(backend, id).await)
}

#[tokio::test]
async fn a_finish_writes_the_state_the_judgement_and_one_event() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        claimed_judge(&backend, "j1").await;
        let completed = Finish {
            threshold_version: Some(4),
            copies: Some(2),
            unless_cancelled: true,
            ..judged("high")
        };
        assert_eq!(
            finish(&backend, "j1", &completed).await,
            Finished::Written,
            "{name}"
        );
        let task = backend.store.get_task("j1").await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        assert_eq!(task.threshold_version, Some(4), "{name}");
        assert!(task.finished_at.is_some(), "{name}");
        assert_eq!(
            outbox_rows(&backend, "j1").await,
            [("completed".into(), false, None, None)],
            "{name}"
        );
        let stored = stored_judgements(&backend, "j1").await;
        assert_eq!(stored.len(), 1, "{name}");
        for held in [
            r#""margin":"0.30000000000000004""#,
            r#""audit_probability":"0.3333333333333333""#,
        ] {
            assert!(stored[0].contains(held), "{name}: {}", stored[0]);
        }
        assert_eq!(
            serde_json::from_str::<Judgement>(&stored[0]).unwrap(),
            judgement("high"),
            "{name}"
        );

        // A failure has no judgement.
        claimed_judge(&backend, "j2").await;
        assert_eq!(
            finish(&backend, "j2", &Finish::new(TaskState::Failed)).await,
            Finished::Written,
            "{name}"
        );
        assert_eq!(stored_judgements(&backend, "j2").await, [""; 0], "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_finish_whose_judgement_or_event_is_refused_writes_nothing() {
    on_every_backend(|backend| async move {
        refuse(&backend, "outbox", "task_id", "'no-event'").await;
        refuse(&backend, "judgements", "task_id", "'no-judgement'").await;
        for id in ["no-event", "no-judgement"] {
            claimed_judge(&backend, id).await;
            let before = task_and_changes(&backend, id).await;
            let result = backend
                .store
                .finish_task(
                    id,
                    Fence::Claim(TOKEN),
                    Delivery::Open { target: None },
                    &judged("high"),
                )
                .await;
            assert!(result.is_err(), "{}: {id}: {result:?}", backend.name);
            assert_unfinished(&backend, id, &before).await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_second_finish_keeps_the_first_judgement() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        claimed_judge(&backend, "j1").await;
        assert_eq!(
            finish(&backend, "j1", &judged("high")).await,
            Finished::Written,
            "{name}"
        );
        let first = task_and_changes(&backend, "j1").await;
        for again in [judged("low"), Finish::new(TaskState::Failed)] {
            assert_eq!(
                finish(&backend, "j1", &again).await,
                Finished::NotHeld,
                "{name}"
            );
        }
        assert_eq!(task_and_changes(&backend, "j1").await, first, "{name}");
        let stored = stored_judgements(&backend, "j1").await;
        assert_eq!(
            stored,
            [serde_json::to_string(&judgement("high")).unwrap()],
            "{name}"
        );
        assert_eq!(outbox_rows(&backend, "j1").await.len(), 1, "{name}");
    })
    .await;
}

#[tokio::test]
async fn of_a_cancel_and_a_finish_unless_cancelled_the_first_wins() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        let unless_cancelled = Finish {
            unless_cancelled: true,
            ..judged("high")
        };

        claimed_judge(&backend, "cancelled").await;
        assert!(
            store.request_cancel("cancelled").await.unwrap().is_stored(),
            "{name}"
        );
        let before = task_and_changes(&backend, "cancelled").await;
        assert_eq!(
            finish(&backend, "cancelled", &unless_cancelled).await,
            Finished::CancelRequested,
            "{name}"
        );
        assert_unfinished(&backend, "cancelled", &before).await;
        assert!(cancel_requested(&backend, "cancelled").await, "{name}");
        // The run that sees the cancel finishes without the condition.
        assert_eq!(
            finish(&backend, "cancelled", &Finish::new(TaskState::Cancelled)).await,
            Finished::Written,
            "{name}"
        );

        claimed_judge(&backend, "finished").await;
        assert_eq!(
            finish(&backend, "finished", &unless_cancelled).await,
            Finished::Written,
            "{name}"
        );
        assert!(
            !store.request_cancel("finished").await.unwrap().is_stored(),
            "{name}"
        );
        assert!(!cancel_requested(&backend, "finished").await, "{name}");
    })
    .await;
}

#[tokio::test]
async fn a_finish_applies_only_with_as_many_copies_as_its_judgement_used() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let using = |copies| Finish {
            copies,
            ..judged("high")
        };
        claimed_judge(&backend, "j1").await;
        let before = task_and_changes(&backend, "j1").await;
        for wrong in [0, 1, 3] {
            assert_eq!(
                finish(&backend, "j1", &using(Some(wrong))).await,
                Finished::CopyGone,
                "{name}: {wrong}"
            );
            assert_unfinished(&backend, "j1", &before).await;
        }
        assert_eq!(
            finish(&backend, "j1", &using(Some(2))).await,
            Finished::Written,
            "{name}"
        );
        assert_eq!(
            stored_refs(&backend, "j1").await,
            [
                (1, "s0".to_string(), Some(copy())),
                (2, "s1".to_string(), Some(copy())),
                (3, "s2".to_string(), None),
            ],
            "{name}"
        );

        for id in ["counts", "does-not-look"] {
            claimed_judge(&backend, id).await;
        }
        clear_copies(&backend, "s0").await;
        let before = task_and_changes(&backend, "counts").await;
        assert_eq!(
            finish(&backend, "counts", &using(Some(2))).await,
            Finished::CopyGone,
            "{name}"
        );
        assert_unfinished(&backend, "counts", &before).await;
        assert_eq!(
            finish(&backend, "does-not-look", &using(None)).await,
            Finished::Written,
            "{name}"
        );
        // Run again, with none of its copies left.
        clear_copies(&backend, "s1").await;
        assert_eq!(
            finish(&backend, "counts", &using(Some(0))).await,
            Finished::Written,
            "{name}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_refused_finish_names_the_claim_then_the_cancel_then_the_copies() {
    on_every_backend(|backend| async move {
        let name = backend.name;
        let store = &*backend.store;
        claimed_judge(&backend, "j1").await;
        assert!(
            store.request_cancel("j1").await.unwrap().is_stored(),
            "{name}"
        );
        let before = task_and_changes(&backend, "j1").await;
        let all = Finish {
            copies: Some(3),
            unless_cancelled: true,
            ..judged("high")
        };
        let copies_only = Finish {
            unless_cancelled: false,
            ..all.clone()
        };
        for (token, finish, expected) in [
            ("someone-else", &all, Finished::NotHeld),
            (TOKEN, &all, Finished::CancelRequested),
            (TOKEN, &copies_only, Finished::CopyGone),
        ] {
            let refused = store
                .finish_task("j1", Fence::Claim(token), Delivery::Off, finish)
                .await
                .unwrap();
            assert_eq!(refused, expected, "{name}");
            assert_unfinished(&backend, "j1", &before).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_a_cancel_racing_a_finish_unless_cancelled_exactly_one_wins() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        let unless_cancelled = Finish {
            unless_cancelled: true,
            ..judged("high")
        };
        for round in 0..100 {
            let id = format!("j{round}");
            claimed_judge(&backend, &id).await;
            let (finished, cancelled) = race(
                round,
                finish(&backend, &id, &unless_cancelled),
                store.request_cancel(&id),
            )
            .await;
            let cancelled = cancelled.unwrap().is_stored();
            let state = store.get_task(&id).await.unwrap().unwrap().state;
            let expected = if cancelled {
                (Finished::CancelRequested, TaskState::Processing)
            } else {
                (Finished::Written, TaskState::Completed)
            };
            let name = backend.name;
            assert_eq!((finished, state), expected, "{name} round {round}");
            assert_eq!(cancel_requested(&backend, &id).await, cancelled, "{name}");
            assert_eq!(
                stored_judgements(&backend, &id).await.len(),
                usize::from(!cancelled),
                "{name} round {round}"
            );
        }
    })
    .await;
}

/// Makes the database note, in the table `losses`, the state a judge has when
/// it loses a copy, in the transaction that takes it.
async fn note_losses(backend: &Backend) {
    backend
        .execute(
            "CREATE TABLE losses (task_id TEXT PRIMARY KEY, state TEXT NOT NULL);
             CREATE TRIGGER note_loss AFTER UPDATE OF copy_json ON task_refs
             WHEN OLD.copy_json IS NOT NULL AND NEW.copy_json IS NULL
             BEGIN
                 INSERT INTO losses SELECT id, state FROM tasks WHERE id = NEW.task_id;
             END;",
            "DEFINE TABLE losses SCHEMALESS;
             DEFINE EVENT note_loss ON TABLE task_refs
             WHEN $event = 'UPDATE' AND $before.copy_json != NONE AND $after.copy_json = NONE
             THEN {
                 CREATE type::record('losses', $after.task_id)
                     SET state = type::record('tasks', $after.task_id).state
             };",
        )
        .await;
}

/// The state [`note_losses`] noted for the judge `id`.
async fn state_at_the_loss(backend: &Backend, id: &str) -> String {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query_scalar("SELECT state FROM losses WHERE task_id = ?")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap()
        }
        Raw::Surreal { client, .. } => client
            .query("RETURN type::record('losses', $id).state")
            .bind(("id", id.to_string()))
            .await
            .unwrap()
            .take::<Option<String>>(0)
            .unwrap()
            .unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finish_racing_the_delete_of_a_source_counted_its_copy_or_finds_it_gone() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        note_losses(&backend).await;
        let using_both = Finish {
            copies: Some(2),
            ..judged("high")
        };
        let step = match backend.raw {
            Raw::Sqlite { .. } => Duration::ZERO,
            Raw::Surreal { .. } => Duration::from_millis(3),
        };
        for round in 0u32..150 {
            let id = format!("j{round}");
            let source = format!("s{round}");
            create_source(store, &source).await;
            let refs = vec![source_ref(1, &source), source_ref(2, "never-stored")];
            claimed_judge_with(&backend, &id, refs).await;
            // SurrealDB takes the copies in the delete's second step, so only
            // a finish that starts well after the delete can come second.
            let finishing = async {
                tokio::time::sleep(step * (round % 15)).await;
                finish(&backend, &id, &using_both).await
            };
            let (finished, deleted) =
                race(u64::from(round), finishing, store.delete_task(&source)).await;
            assert!(deleted.unwrap().unwrap().deleted_now);
            // Written only when the copy was lost after the finish.
            let expected = match state_at_the_loss(&backend, &id).await.as_str() {
                "completed" => Finished::Written,
                _ => Finished::CopyGone,
            };
            assert_eq!(finished, expected, "{} round {round}", backend.name);
            assert_eq!(stored_refs(&backend, &id).await[0].2, None);
            let judgements = stored_judgements(&backend, &id).await.len();
            assert_eq!(
                judgements,
                usize::from(finished == Finished::Written),
                "{} round {round}",
                backend.name
            );
        }
    })
    .await;
}

/// The other write's transaction is held open while the finish runs, so the
/// two overlap for certain: one of them must conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn surreal_a_finish_inside_an_open_cancel_or_loss_of_a_copy_never_lands_beside_it() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let backend = Backend::surreal(&scratch);
            for (id, write, refusal) in [
                (
                    "cancel",
                    "UPDATE tasks:cancel SET cancel_requested = true",
                    Finished::CancelRequested,
                ),
                (
                    "loss",
                    "UPDATE task_refs:['loss', 1] SET copy_json = NONE",
                    Finished::CopyGone,
                ),
            ] {
                claimed_judge(&backend, id).await;
                let held_open = async {
                    scratch
                        .client()
                        .query(format!(
                            "BEGIN TRANSACTION; {write} RETURN NONE; SLEEP 1s; COMMIT TRANSACTION;"
                        ))
                        .await
                        .and_then(surrealdb::IndexedResults::check)
                };
                let conditional = Finish {
                    copies: Some(2),
                    unless_cancelled: true,
                    ..judged("high")
                };
                let finishing = async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    finish(&backend, id, &conditional).await
                };
                let (other, finished) = tokio::join!(held_open, finishing);
                let expected = if other.is_ok() {
                    refusal
                } else {
                    Finished::Written
                };
                assert_eq!(finished, expected, "{id}: {other:?}");
            }
        })
        .await;
}

const GRACE: Duration = Duration::from_secs(600);

/// What a node that takes over lapsed claims asks for, configured with no
/// judge.
fn expired_query() -> ClaimQuery {
    ClaimQuery::new(ClaimMode::Expired, "node-b", GRACE, 1000)
}

/// Creates `task` held by an instance that stopped `ago`.
async fn create_lapsed(backend: &Backend, task: &Task, ago: Duration) {
    let judge = new_judge(Vec::new());
    let (input, judge) = match task.kind {
        TaskKind::Classify => (TaskInput::new(Input::Text("t".into())), None),
        TaskKind::Judge => (TaskInput::new(subject(&[])), Some(&judge)),
    };
    backend
        .store
        .create_task(task, &input, judge, Some(&lease(TOKEN)), None)
        .await
        .unwrap();
    expire(backend, &task.id, ago).await;
}

fn bulk_classify(id: &str) -> Task {
    Task {
        class: WorkClass::Bulk,
        ..classify(id)
    }
}

fn judge_of(id: &str, judge: &str) -> Task {
    Task {
        judge: Some(judge.parse().unwrap()),
        ..judge_task(id)
    }
}

/// Moves the task's deadline to `secs` from now.
async fn plant_deadline(backend: &Backend, id: &str, secs: i64) {
    let now = std::time::SystemTime::now().unix_secs();
    plant(backend, id, "deadline_at", (now + secs) * 1000).await;
}

async fn claimable(backend: &Backend, query: &ClaimQuery) -> Vec<Claimable> {
    backend.store.claimable_tasks(query).await.unwrap()
}

async fn claimable_ids(backend: &Backend, query: &ClaimQuery) -> Vec<String> {
    let rows = claimable(backend, query).await;
    rows.into_iter().map(|row| row.id).collect()
}

#[tokio::test]
async fn a_claimable_task_fits_one_of_the_six_rules() {
    const RECENT: Duration = Duration::from_secs(5);
    const PAST_HALF: Duration = Duration::from_secs(330);
    const PAST_GRACE: Duration = Duration::from_secs(660);
    /// What makes a task due whatever the room.
    enum Due {
        No,
        Cancel,
        Deadline,
    }
    on_every_backend(|backend| async move {
        // Room for interactive tasks and the judge `roomy`; `full` is
        // configured here without room, `other` isn't.
        let query = ClaimQuery {
            bulk: false,
            judges_with_room: vec!["roomy".parse().unwrap()],
            judges_here: vec!["roomy".parse().unwrap(), "full".parse().unwrap()],
            ..expired_query()
        };
        let nameless = Task {
            judge: None,
            ..judge_task("nameless")
        };
        let cases = [
            (classify("class-with-room"), RECENT, Due::No, true),
            (
                bulk_classify("class-without-room"),
                PAST_GRACE,
                Due::No,
                false,
            ),
            (judge_of("judge-with-room", "roomy"), RECENT, Due::No, true),
            (
                judge_of("judge-without-room", "full"),
                RECENT,
                Due::No,
                false,
            ),
            (judge_of("here-past-half", "full"), PAST_HALF, Due::No, true),
            (
                judge_of("elsewhere-past-half", "other"),
                PAST_HALF,
                Due::No,
                false,
            ),
            (
                judge_of("elsewhere-past-grace", "other"),
                PAST_GRACE,
                Due::No,
                true,
            ),
            (nameless, PAST_GRACE, Due::No, true),
            (bulk_classify("bulk-cancelled"), RECENT, Due::Cancel, true),
            (
                judge_of("full-cancelled", "full"),
                RECENT,
                Due::Cancel,
                true,
            ),
            (
                judge_of("other-cancelled", "other"),
                RECENT,
                Due::Cancel,
                true,
            ),
            (bulk_classify("bulk-overdue"), RECENT, Due::Deadline, true),
            (
                judge_of("full-overdue", "full"),
                RECENT,
                Due::Deadline,
                true,
            ),
            (
                judge_of("other-overdue", "other"),
                RECENT,
                Due::Deadline,
                true,
            ),
        ];
        for (task, ago, due, _) in &cases {
            create_lapsed(&backend, task, *ago).await;
            match due {
                Due::No => {}
                Due::Cancel => assert!(
                    backend
                        .store
                        .request_cancel(&task.id)
                        .await
                        .unwrap()
                        .is_stored()
                ),
                Due::Deadline => plant_deadline(&backend, &task.id, -60).await,
            }
        }
        let returned = claimable_ids(&backend, &query).await;
        for (task, _, _, expected) in &cases {
            assert_eq!(
                returned.contains(&task.id),
                *expected,
                "{}: {}",
                backend.name,
                task.id
            );
        }

        // Without room for interactive tasks, theirs waits too.
        let no_room = ClaimQuery {
            interactive: false,
            bulk: true,
            ..query.clone()
        };
        let returned = claimable_ids(&backend, &no_room).await;
        assert!(!returned.contains(&"class-with-room".to_string()));
        assert!(returned.contains(&"class-without-room".to_string()));

        // Force takes them all, but still not the two lists.
        let forced = ClaimQuery {
            mode: ClaimMode::Force,
            interactive: false,
            judges_with_room: Vec::new(),
            judges_here: Vec::new(),
            ..query
        };
        let rows = claimable(&backend, &forced).await;
        assert_eq!(rows.len(), cases.len(), "{}", backend.name);
        for (task, _, due, _) in &cases {
            let row = rows.iter().find(|row| row.id == task.id).unwrap();
            assert_eq!(
                (row.kind, &row.judge, row.class),
                (task.kind, &task.judge, task.class),
                "{}: {}",
                backend.name,
                task.id
            );
            assert_eq!(
                row.past_deadline,
                matches!(due, Due::Deadline),
                "{}: {}",
                backend.name,
                task.id
            );
        }
        let listed = ClaimQuery {
            running: vec!["class-with-room".into()],
            unrunnable: vec!["class-without-room".into()],
            ..forced
        };
        let rows = claimable(&backend, &listed).await;
        assert_eq!(rows.len(), cases.len() - 2, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn tasks_without_room_never_push_one_with_room_off_the_page() {
    on_every_backend(|backend| async move {
        let mut tasks = vec![(classify("interactive"), 20)];
        for n in 0..100 {
            tasks.push((bulk_classify(&format!("bulk-{n}")), 10));
            tasks.push((judge_task(&format!("judge-{n}")), 10));
        }
        for (task, created_at) in &tasks {
            create_lapsed(&backend, task, Duration::from_secs(5)).await;
            plant(&backend, &task.id, "created_at", *created_at).await;
        }

        let page = ClaimQuery {
            bulk: false,
            judges_here: vec!["spam".parse().unwrap()],
            limit: 64,
            ..expired_query()
        };
        assert_eq!(
            claimable_ids(&backend, &page).await,
            ["interactive"],
            "{}",
            backend.name
        );
        // With room for bulk they come first, being older.
        let rows = claimable(&backend, &ClaimQuery { bulk: true, ..page }).await;
        assert_eq!(rows.len(), 64, "{}", backend.name);
        assert!(rows.iter().all(|row| row.created_at == 10));
    })
    .await;
}

#[tokio::test]
async fn a_full_judges_task_is_offered_at_half_the_grace_where_it_is_configured_and_at_the_grace_elsewhere()
 {
    on_every_backend(|backend| async move {
        let here = ClaimQuery {
            judges_here: vec!["spam".parse().unwrap()],
            ..expired_query()
        };
        let elsewhere = expired_query();
        create_lapsed(&backend, &judge_task("j1"), Duration::ZERO).await;
        for (ago, half_grace, stale) in [(270, false, false), (330, true, false), (630, true, true)]
        {
            expire(&backend, "j1", Duration::from_secs(ago)).await;
            for (query, offered) in [(&here, half_grace), (&elsewhere, stale)] {
                let rows = claimable(&backend, query).await;
                assert_eq!(rows.len(), usize::from(offered), "{} {ago}s", backend.name);
                for row in rows {
                    assert_eq!(
                        (row.half_grace, row.stale),
                        (half_grace, stale),
                        "{} {ago}s",
                        backend.name
                    );
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn a_task_the_node_cannot_run_is_offered_once_it_only_has_to_end_and_its_own_runs_never() {
    on_every_backend(|backend| async move {
        for id in ["waits", "cancelled", "overdue", "in-time"] {
            create_lapsed(&backend, &classify(id), Duration::from_secs(5)).await;
        }
        assert!(
            backend
                .store
                .request_cancel("cancelled")
                .await
                .unwrap()
                .is_stored()
        );
        plant_deadline(&backend, "overdue", -60).await;
        plant_deadline(&backend, "in-time", 60).await;
        let ids: Vec<String> = task_ids(&backend).await;
        for mode in [ClaimMode::Expired, ClaimMode::Force] {
            let unrunnable = ClaimQuery {
                mode,
                unrunnable: ids.clone(),
                ..expired_query()
            };
            let mut offered = claimable_ids(&backend, &unrunnable).await;
            offered.sort_unstable();
            assert_eq!(
                offered,
                ["cancelled", "overdue"],
                "{} {mode:?}",
                backend.name
            );
            let running = ClaimQuery {
                running: ids.clone(),
                ..unrunnable
            };
            assert!(
                claimable_ids(&backend, &running).await.is_empty(),
                "{} {mode:?}",
                backend.name
            );
        }
    })
    .await;
}

#[tokio::test]
async fn a_claim_tells_the_time_left_on_the_databases_clock() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create_judge(store, "in-time", Vec::new()).await;
        let without = TaskInput::new(Input::Text("t".into()));
        store
            .create_task(&classify("without"), &without, None, None, None)
            .await
            .unwrap();
        let short = NewJudge {
            deadline: Duration::from_millis(50),
            ..new_judge(Vec::new())
        };
        store
            .create_task(
                &judge_task("overdue"),
                &TaskInput::new(subject(&[])),
                Some(&short),
                None,
                None,
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        let rows = claimable(&backend, &expired_query()).await;
        let overdue: Vec<&str> = rows
            .iter()
            .filter(|row| row.past_deadline)
            .map(|row| row.id.as_str())
            .collect();
        assert_eq!(overdue, ["overdue"], "{}", backend.name);

        let claim = async |id: &str| {
            store
                .claim_task(id, &lease(TOKEN), ClaimMode::Open, GRACE)
                .await
                .unwrap()
                .unwrap()
        };
        let left = claim("in-time").await.deadline_in.unwrap();
        assert!(
            left <= HOUR && left > HOUR - Duration::from_secs(1),
            "{}: {left:?}",
            backend.name
        );
        assert_eq!(
            claim("overdue").await.deadline_in,
            Some(Duration::ZERO),
            "{}",
            backend.name
        );
        assert_eq!(claim("without").await.deadline_in, None, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn surreal_a_task_stored_before_classes_is_offered_as_interactive() {
    on_every_backend(|backend| async move {
        let Raw::Surreal { client, .. } = &backend.raw else {
            return;
        };
        create_source(&*backend.store, "old").await;
        client
            .query("UPDATE tasks:old UNSET class, judge, deadline_at")
            .await
            .and_then(surrealdb::IndexedResults::check)
            .unwrap();
        let query = ClaimQuery {
            bulk: false,
            ..expired_query()
        };
        let rows = claimable(&backend, &query).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].class, WorkClass::Interactive);
        assert!(!rows[0].past_deadline);
        let no_room = ClaimQuery {
            interactive: false,
            bulk: true,
            ..query
        };
        assert!(claimable(&backend, &no_room).await.is_empty());
    })
    .await;
}
