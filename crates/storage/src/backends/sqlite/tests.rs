use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use apollo_config::SqliteConfig;
use apollo_domain::SystemTimeExt;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{Input, RunProfile, StepState, Task, TaskKind, Url};
use apollo_domain::value::{Classification, Prediction, Sample, Value};
use apollo_domain::{BlockedHash, TaskState};

use super::SqliteStorage;
use super::clean_up::{
    CANCELLED_WAITING, HELD_BY, LAPSED, OVERDUE_HELD, OVERDUE_WAITING, RETIE_ALL, TIED_TO_GONE,
    WAITING_KINDS, WAITING_OF,
};
use super::counts::{
    COUNT_HELD_BY, COUNT_LINE, NEXT_LINE, POSITION, UNFINISHED_OF, UNFINISHED_UPLOADS, UPLOADS_OF,
    WAITING_OF_JUDGE,
};
use super::line::{ENTERED, FREE, NOT_FREED, RENEW, STILL_WAITING, look_sql};
use super::result::MARK_CHANGED;
use crate::dto::{ClaimQuery, Held, TaskInput, Update};
use crate::store::{
    BlocklistStore, CacheStore, LeaseStore, LineStore, OutboxStore, ResultStore, SampleStore,
    TaskInputStore, TaskStore,
};
use crate::testing::StorageTestExt;
use crate::{ClaimMode, Delivery, Fence, Finish, Finished, Lease};

/// A database file, removed with the returned directory.
fn temp_config() -> (tempfile::TempDir, SqliteConfig) {
    let dir = tempfile::tempdir().unwrap();
    let config = SqliteConfig {
        path: dir.path().join("test.db").to_string_lossy().into_owned(),
        wal: true,
        busy_timeout: 5000,
        max_connections: 1,
    };
    (dir, config)
}

async fn migrated(config: &SqliteConfig) -> SqliteStorage {
    let store = SqliteStorage::connect(config).await.unwrap();
    store.migrate().await.unwrap();
    store
}

fn lease(token: &str) -> Lease<'_> {
    Lease {
        token,
        node: "n",
        process: "p",
        ttl: Duration::from_secs(60),
    }
}

fn image_input() -> TaskInput {
    TaskInput::new(Input::Image(Url {
        main: "http://x/a.jpg".into(),
        fallback: Some("http://y/a.jpg".into()),
    }))
}

/// Creates the queued task `id`, claimed with `token`.
async fn create(store: &SqliteStorage, id: &str, token: &str) {
    let task = Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    store
        .create_task(&task, &image_input(), None, Some(&lease(token)), None)
        .await
        .unwrap();
}

async fn state(store: &SqliteStorage, id: &str) -> TaskState {
    store.get_task(id).await.unwrap().unwrap().state
}

fn slot(step: &str) -> Slot {
    Slot::Unit {
        unit: Unit::Part(0),
        step: step.parse().unwrap(),
    }
}

fn classification(score: f32) -> Classification {
    Classification::new(vec![Prediction::new(7, "seven", score)])
}

fn done(score: f32) -> Update {
    Update {
        model: "general".parse().unwrap(),
        from_model: None,
        state: StepState::Done,
        value: Some(Value::Classification(classification(score))),
        triggered: vec![7],
        content_hash: Some("c".repeat(64)),
        low_quality: false,
        mr1: Some("mr1-a".into()),
        complete: true,
        basis: None,
        error: None,
        retries: 0,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stores_opened_together_on_a_new_file_all_open_and_migrate() {
    // A race, so it takes a few rounds to show.
    for _ in 0..10 {
        let (_dir, config) = temp_config();
        let opens: Vec<_> = (0..8)
            .map(|_| {
                let config = config.clone();
                tokio::spawn(async move {
                    let store = SqliteStorage::connect(&config).await?;
                    store.migrate().await
                })
            })
            .collect();
        let mut failed = Vec::new();
        for open in opens {
            if let Err(e) = open.await.unwrap() {
                failed.push(e.to_string());
            }
        }
        assert!(
            failed.is_empty(),
            "{} of 8 opens failed: {failed:?}",
            failed.len()
        );
    }
}

#[tokio::test]
async fn deleted_content_is_overwritten_in_the_file() {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    let secure_delete: i64 = sqlx::query_scalar("PRAGMA secure_delete")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(secure_delete, 1);
}

#[tokio::test]
async fn a_task_runs_from_create_to_purge_and_resumes_after_a_restart() {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    store.migrate().await.unwrap();
    create(&store, "task-1", "first").await;

    // Round-trips, with the fallback URL; no results until a run writes them.
    let task = store.get_task("task-1").await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Queued);
    assert!(task.results.is_empty());
    assert_eq!(
        store.task_input("task-1").await.unwrap(),
        Some(image_input())
    );

    // A finished step and a scan checkpoint, under the claim.
    store.hold_plain("task-1", Fence::Claim("first")).await;
    let general = slot("general");
    assert!(
        store
            .write_batch(
                "task-1",
                Fence::Claim("first"),
                &[(general.clone(), done(0.99))]
            )
            .await
            .unwrap()
    );
    let scan = slot("nsfw");
    let sample = Sample {
        index: 0,
        start: 1.5,
        end: 1.5,
        classification: classification(0.8),
    };
    assert!(
        store
            .append_samples(
                "task-1",
                &scan,
                "mr1-s",
                std::slice::from_ref(&sample),
                Fence::Claim("first")
            )
            .await
            .unwrap()
    );
    assert!(
        store
            .set_task_state("task-1", TaskState::Processing, Fence::Claim("first"))
            .await
            .unwrap()
    );

    // The process stops without handing its claim back; the next one opens
    // the same file and takes the task over, counting an attempt.
    drop(store);
    let store = migrated(&config).await;
    let claimable = store
        .claimable_tasks(&ClaimQuery::new(ClaimMode::Force, "n", Duration::ZERO, 100))
        .await
        .unwrap();
    assert_eq!(
        claimable
            .iter()
            .map(|c| (c.id.as_str(), c.state))
            .collect::<Vec<_>>(),
        [("task-1", TaskState::Processing)]
    );
    assert_eq!(
        store
            .claim_task("task-1", &lease("second"), ClaimMode::Force, Duration::ZERO)
            .await
            .unwrap()
            .map(|claim| claim.attempts),
        Some(1)
    );
    // The run before the restart is read back.
    assert_eq!(
        store.results("task-1").await.unwrap(),
        [(general, done(0.99))]
    );
    assert_eq!(
        store.load_samples("task-1", &scan).await.unwrap(),
        [(sample, Some("mr1-s".into()))]
    );

    // The finish writes its pending event, which its holder delivers.
    let delivery = Delivery::Claim {
        holder: "n/p",
        target: "t://x",
        ttl: Duration::from_secs(30),
    };
    assert_eq!(
        store
            .finish_task(
                "task-1",
                Fence::Claim("second"),
                delivery,
                &Finish {
                    threshold_version: Some(3),
                    ..Finish::new(TaskState::Completed)
                }
            )
            .await
            .unwrap(),
        Finished::Written
    );
    let task = store.get_task("task-1").await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(task.threshold_version, Some(3));
    assert!(task.finished_at.is_some());
    assert_eq!(store.pending_events().await.unwrap().len(), 1);
    assert!(store.mark_event_delivered("task-1", "n/p").await.unwrap());
    assert!(store.pending_events().await.unwrap().is_empty());

    // Retention removes the finished task with everything it owns.
    assert_eq!(
        store
            .purge_finished_before(SystemTime::now().unix_secs() + 10)
            .await
            .unwrap(),
        1
    );
    assert!(store.get_task("task-1").await.unwrap().is_none());
    assert!(store.task_input("task-1").await.unwrap().is_none());
    assert!(store.results("task-1").await.unwrap().is_empty());
    assert!(
        store
            .load_samples("task-1", &scan)
            .await
            .unwrap()
            .is_empty()
    );
}

fn blocked(digit: char, reference: Option<&str>) -> BlockedHash {
    BlockedHash {
        hash: digit.to_string().repeat(64),
        category: 1,
        reference: reference.map(str::to_string),
    }
}

#[tokio::test]
async fn blocklist_tombstones_lose_their_reference_and_references_are_indexed() {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    let (gone, kept, later) = (
        blocked('a', Some("case-1")),
        blocked('b', Some("case-1")),
        blocked('c', Some("case-2")),
    );
    store.blocklist_create("bl").await.unwrap();
    store
        .blocklist_apply(
            "bl",
            &[gone.clone(), kept.clone(), later.clone()],
            &[],
            "admin",
        )
        .await
        .unwrap();
    let references = async || -> Vec<(String, Option<String>, bool)> {
        sqlx::query_as("SELECT hash, reference, removed FROM pdq_entry ORDER BY hash")
            .fetch_all(&store.pool)
            .await
            .unwrap()
    };

    // Removed by hash: the tombstone drops its reference.
    store
        .blocklist_apply("bl", &[], std::slice::from_ref(&gone.hash), "admin")
        .await
        .unwrap();
    assert_eq!(
        references().await,
        [
            (gone.hash.clone(), None, true),
            (kept.hash.clone(), Some("case-1".into()), false),
            (later.hash.clone(), Some("case-2".into()), false),
        ]
    );
    // Removed by reference: so does every entry removed with it.
    let (_, removed) = store
        .blocklist_remove_reference("bl", "case-1", "admin")
        .await
        .unwrap();
    assert_eq!(removed, std::slice::from_ref(&kept.hash));
    assert_eq!(
        references().await,
        [
            (gone.hash, None, true),
            (kept.hash, None, true),
            (later.hash, Some("case-2".into()), false),
        ]
    );

    // Removal by reference reads the index.
    let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(
        "EXPLAIN QUERY PLAN SELECT hash FROM pdq_entry
         WHERE list = 'bl' AND reference = 'case-2' AND removed = 0",
    )
    .fetch_all(&store.pool)
    .await
    .unwrap();
    assert!(
        plan.iter().any(|r| r.3.contains("idx_pdq_entry_reference")),
        "{plan:?}"
    );
}

#[tokio::test]
async fn a_cancel_applies_only_to_an_active_task() {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    create(&store, "task-1", "t1").await;

    // Requested on an unfinished task: its run sees it and finishes it.
    assert!(store.request_cancel("task-1").await.unwrap().is_stored());
    assert!(store.request_cancel("task-1").await.unwrap().is_stored());
    let claimable = store
        .claimable_tasks(&ClaimQuery::new(ClaimMode::Force, "n", Duration::ZERO, 100))
        .await
        .unwrap();
    assert_eq!(claimable[0].state, TaskState::Cancelled);
    store.hold_plain("task-1", Fence::Claim("t1")).await;
    assert_eq!(
        store
            .finish_task(
                "task-1",
                Fence::Claim("t1"),
                Delivery::Off,
                &Finish::new(TaskState::Cancelled)
            )
            .await
            .unwrap(),
        Finished::Written
    );
    assert_eq!(state(&store, "task-1").await, TaskState::Cancelled);
    // Nor is a cancelled task finished otherwise.
    assert_eq!(
        store
            .finish_task(
                "task-1",
                Fence::Claim("t1"),
                Delivery::Off,
                &Finish::new(TaskState::Completed)
            )
            .await
            .unwrap(),
        Finished::NotHeld
    );
    assert_eq!(state(&store, "task-1").await, TaskState::Cancelled);

    // A finished task is never marked.
    create(&store, "task-2", "t2").await;
    store.hold_plain("task-2", Fence::Claim("t2")).await;
    assert_eq!(
        store
            .finish_task(
                "task-2",
                Fence::Claim("t2"),
                Delivery::Off,
                &Finish::new(TaskState::Completed)
            )
            .await
            .unwrap(),
        Finished::Written
    );
    assert!(!store.request_cancel("task-2").await.unwrap().is_stored());
    assert_eq!(state(&store, "task-2").await, TaskState::Completed);
    assert!(
        !store
            .set_task_state("task-2", TaskState::Processing, Fence::Unchecked)
            .await
            .unwrap()
    );
    assert!(!store.request_cancel("missing").await.unwrap().is_stored());
}

#[tokio::test]
async fn only_a_claim_never_handed_back_counts_an_attempt() {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    create(&store, "task-1", "first").await;
    let claim = async |token| {
        store
            .claim_task("task-1", &lease(token), ClaimMode::Force, Duration::ZERO)
            .await
            .unwrap()
            .map(|claim| claim.attempts)
    };

    // The first run crashed: its claim was never handed back.
    assert_eq!(claim("second").await, Some(1));
    // A graceful stop hands it back: the next claim counts nothing.
    let held = Held {
        task_id: "task-1".into(),
        token: "second".into(),
    };
    assert_eq!(store.release_claims(&[held]).await.unwrap(), 1);
    assert_eq!(claim("third").await, Some(1));
    assert_eq!(store.get_task("task-1").await.unwrap().unwrap().attempts, 1);

    // A finished task isn't claimed.
    store.hold_plain("task-1", Fence::Claim("third")).await;
    assert_eq!(
        store
            .finish_task(
                "task-1",
                Fence::Claim("third"),
                Delivery::Off,
                &Finish::new(TaskState::Completed)
            )
            .await
            .unwrap(),
        Finished::Written
    );
    assert_eq!(claim("fourth").await, None);
}

#[tokio::test]
async fn cache_purge_drops_only_stale_entries() {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    create(&store, "t", "t").await;
    let output = Value::Classification(Classification::default());
    assert!(
        store
            .cache_store("t", "h", "m", "main", &output, Fence::Claim("t"))
            .await
            .unwrap()
    );
    assert!(
        store
            .url_cache_store("t", "u", "m", "main", "h", Fence::Claim("t"))
            .await
            .unwrap()
    );

    // Nothing is older than an hour ago.
    assert_eq!(
        store
            .purge_cache_before(SystemTime::now().unix_secs() - 3600)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        store.cache_lookup("h", "m", "main", 0).await.unwrap(),
        Some(output)
    );
    assert_eq!(
        store
            .url_cache_lookup("u", "m", "main", 0)
            .await
            .unwrap()
            .as_deref(),
        Some("h")
    );

    assert_eq!(
        store
            .purge_cache_before(SystemTime::now().unix_secs() + 10)
            .await
            .unwrap(),
        2
    );
    assert!(
        store
            .cache_lookup("h", "m", "main", 0)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .url_cache_lookup("u", "m", "main", 0)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_untied_local_file_is_tied_to_the_main_that_opens_the_file_also_after_an_update_without_a_name()
 {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    let url = |main: &str, fallback: Option<&str>| {
        Input::Image(Url {
            main: main.into(),
            fallback: fallback.map(str::to_string),
        })
    };
    let web = "https://example.com/a.png";
    for (id, input, pin) in [
        ("main", url("/media/a.png", None), None),
        ("fallback", url(web, Some("file:///media/a.png")), None),
        ("claimed", url("a.png", None), None),
        ("web", url(web, Some(web)), None),
        ("text", Input::Text("/media/a.png".into()), None),
        ("tied", url("/media/a.png", None), Some("main-b")),
        ("finished", url("/media/a.png", None), None),
    ] {
        let task = Task::new(id, TaskKind::Classify, "r", RunProfile::Normal, None);
        let claim = (id == "claimed").then(|| lease("claim-1"));
        store
            .create_task(&task, &TaskInput::new(input), None, claim.as_ref(), pin)
            .await
            .unwrap();
    }
    let done = Finish::new(TaskState::Completed);
    store.hold_plain("finished", Fence::Unchecked).await;
    let finished = store.finish_task("finished", Fence::Unchecked, Delivery::Off, &done);
    assert_eq!(finished.await.unwrap(), Finished::Written);
    // Form 1 has no number.
    sqlx::query("DELETE FROM database_form")
        .execute(&store.pool)
        .await
        .unwrap();

    // A command updates the file; it has no name.
    store.migrate().await.unwrap();
    let ties: i64 = sqlx::query_scalar("SELECT COUNT(pin) FROM tasks")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(ties, 1);
    store.migrate_as(Some("main-a")).await.unwrap();
    // A tie stays.
    store.migrate_as(Some("main-c")).await.unwrap();
    let tied: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT id, pin FROM tasks ORDER BY id")
            .fetch_all(&store.pool)
            .await
            .unwrap();
    let tied: Vec<(&str, Option<&str>)> = tied
        .iter()
        .map(|(id, pin)| (id.as_str(), pin.as_deref()))
        .collect();
    assert_eq!(
        tied,
        [
            ("claimed", Some("main-a")),
            ("fallback", Some("main-a")),
            ("finished", None),
            ("main", Some("main-a")),
            ("text", None),
            ("tied", Some("main-b")),
            ("web", None),
        ]
    );
}

/// The steps of the plan of `sql`.
async fn plan(store: &SqliteStorage, sql: String) -> Vec<String> {
    let steps: Vec<(i64, i64, i64, String)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")))
            .fetch_all(&store.pool)
            .await
            .unwrap();
    steps.into_iter().map(|step| step.3).collect()
}

#[tokio::test]
async fn a_look_reads_each_line_in_order_from_its_index() {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    let line =
        "SEARCH tasks USING INDEX idx_tasks_line (place=? AND class=? AND (queued_at,id)>(?,?))";
    for lines in [1, 3] {
        let steps = plan(&store, look_sql(lines)).await;
        let of_tasks: Vec<_> = steps.iter().filter(|s| s.contains(" tasks")).collect();
        assert_eq!(of_tasks, vec![line; lines], "{steps:?}");
        assert!(
            !steps.iter().any(|s| s.contains("TEMP B-TREE")),
            "{steps:?}"
        );
    }
    for (sql, expected) in [
        (
            ENTERED,
            "SEARCH tasks USING INDEX idx_tasks_lease (state=? AND lease_until>?)",
        ),
        (
            STILL_WAITING,
            "SEARCH tasks USING INDEX sqlite_autoindex_tasks_1 (id=?)",
        ),
        (
            RENEW,
            "SEARCH tasks USING INDEX sqlite_autoindex_tasks_1 (id=?)",
        ),
        (
            FREE,
            "SEARCH tasks USING INDEX sqlite_autoindex_tasks_1 (id=?)",
        ),
        (
            NOT_FREED,
            "SEARCH tasks USING INDEX sqlite_autoindex_tasks_1 (id=?)",
        ),
    ] {
        let steps = plan(&store, sql.to_string()).await;
        assert!(steps.iter().any(|s| s == expected), "{steps:?}");
    }
}

#[tokio::test]
async fn a_batch_of_a_run_finds_its_task_and_its_slots_by_their_keys() {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    let steps = plan(&store, MARK_CHANGED.to_string()).await;
    for expected in [
        "SEARCH tasks USING INDEX sqlite_autoindex_tasks_1 (id=?)",
        "SEARCH results USING INDEX sqlite_autoindex_results_1 (task_id=? AND unit=? AND step=?)",
    ] {
        assert!(steps.iter().any(|step| step == expected), "{steps:?}");
    }
}

#[tokio::test]
async fn no_read_of_the_clean_up_scans_the_tasks() {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    for (sql, expected) in [
        (
            LAPSED,
            "idx_tasks_lease (state=? AND lease_until>? AND lease_until<?)",
        ),
        (
            OVERDUE_WAITING,
            "idx_tasks_deadline (state=? AND deadline_at>? AND deadline_at<?)",
        ),
        (
            OVERDUE_HELD,
            "idx_tasks_deadline (state=? AND deadline_at>? AND deadline_at<?)",
        ),
        (
            CANCELLED_WAITING,
            "idx_tasks_cancel (state=? AND cancel_requested=?)",
        ),
        (TIED_TO_GONE, "idx_tasks_pin (state=? AND pin>?)"),
        // Any index that starts with the state.
        (WAITING_OF, "(state=?)"),
        (WAITING_KINDS, "(state=?)"),
        (HELD_BY, "(state=?)"),
        (RETIE_ALL, "idx_tasks_pin (state=? AND pin>?)"),
    ] {
        let steps = plan(&store, sql.to_string()).await;
        let of_tasks: Vec<_> = steps.iter().filter(|s| s.contains(" tasks")).collect();
        assert_eq!(of_tasks.len(), 1, "{steps:?}");
        assert!(
            of_tasks[0].starts_with("SEARCH tasks USING ") && of_tasks[0].ends_with(expected),
            "{expected}: {steps:?}"
        );
    }
}

#[tokio::test]
async fn no_count_reads_a_finished_task_or_the_whole_line() {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    let line = "SEARCH tasks USING INDEX idx_tasks_line (place=? AND class=? AND queued_at>?)";
    let judge = "SEARCH tasks USING COVERING INDEX idx_tasks_judge (judge=? AND state=?)";
    let by_id = |name: &str| format!("SEARCH {name} USING INDEX sqlite_autoindex_tasks_1 (id=?)");
    let own = by_id("own");
    for (sql, expected) in [
        (
            NEXT_LINE,
            &[
                "SEARCH tasks USING COVERING INDEX idx_tasks_line (place=? AND class>?)",
                "SEARCH tasks USING COVERING INDEX idx_tasks_line (place>?)",
            ][..],
        ),
        (COUNT_LINE, &[line, line]),
        (UNFINISHED_OF, &[judge]),
        (WAITING_OF_JUDGE, &[judge]),
        // Any index that starts with the state.
        (COUNT_HELD_BY, &["(state=?)"]),
        (
            POSITION,
            &[
                &own,
                "SEARCH ahead USING COVERING INDEX idx_tasks_line \
                 (place=? AND class=? AND queued_at<?)",
            ],
        ),
        (
            UPLOADS_OF,
            &[
                "SEARCH tasks USING INDEX idx_tasks_pin (state=? AND pin=?)",
                "SEARCH task_inputs USING INDEX sqlite_autoindex_task_inputs_1 (task_id=?)",
            ],
        ),
        (
            UNFINISHED_UPLOADS,
            &[
                "(state=?)",
                "SEARCH task_inputs USING INDEX sqlite_autoindex_task_inputs_1 (task_id=?)",
            ],
        ),
    ] {
        let mut steps = plan(&store, sql.to_string()).await;
        steps.retain(|step| step.contains(" USING ") || step.contains("SCAN task"));
        assert_eq!(steps.len(), expected.len(), "{sql}: {steps:?}");
        for (step, expected) in steps.iter().zip(expected) {
            assert!(
                step.starts_with("SEARCH ") && step.ends_with(expected),
                "{sql}: {steps:?}"
            );
        }
    }
}

/// How many steps the database takes for `run`, on the one connection of
/// `store`.
async fn steps_of(store: &SqliteStorage, run: impl Future<Output = ()>) -> usize {
    let steps = Arc::new(AtomicUsize::new(0));
    let counted = steps.clone();
    let mut db = store.pool.acquire().await.unwrap();
    db.lock_handle()
        .await
        .unwrap()
        .set_progress_handler(1, move || {
            counted.fetch_add(1, Ordering::Relaxed);
            true
        });
    drop(db);
    run.await;
    let mut db = store.pool.acquire().await.unwrap();
    db.lock_handle().await.unwrap().remove_progress_handler();
    steps.load(Ordering::Relaxed)
}

#[tokio::test]
async fn a_count_takes_as_long_in_front_of_ten_thousand_tasks_as_of_a_few_hundred() {
    let (_dir, config) = temp_config();
    let store = migrated(&config).await;
    let mut taken = Vec::new();
    // Four lines, first with 200 tasks each and then with 2,500.
    for (from, to) in [(0, 799), (800, 9_999)] {
        sqlx::query(
            "WITH RECURSIVE n(i) AS (SELECT ?1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
             INSERT INTO tasks (id, kind, state, revision, profile, place, class, queued_at,
                                created_at, updated_at)
             SELECT printf('t%05d', i), 'classify', 'queued', 'rev-1', 'normal',
                    iif(i % 2, 'any', 'main'), iif(i / 2 % 2, 'bulk', 'interactive'), i, 0, 0
             FROM n",
        )
        .bind(from)
        .bind(to)
        .execute(&store.pool)
        .await
        .unwrap();
        let count = steps_of(&store, async {
            let counts = store.waiting_counts(100).await.unwrap();
            let tasks: Vec<u32> = counts.iter().map(|count| count.tasks).collect();
            assert_eq!(tasks, [101; 4]);
        });
        taken.push(count.await);
    }
    assert!(taken[0] > 400, "{taken:?}");
    assert!(taken[1] < taken[0] + taken[0] / 10, "{taken:?}");
}
