//! Claims, renewal, hand-back and takeover.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::TaskState;
use apollo_domain::task::{Input, RunProfile, Task, TaskKind, Url};
use apollo_storage::backends::SurrealStorage;
use apollo_storage::dto::TaskInput;
use apollo_storage::store::Storage;
use apollo_storage::testing::{StorageTestExt, SurrealScratch};
use apollo_storage::{ClaimMode, ClaimQuery, Claimable, Fence, Held, Lease, Renewal, TaskCursor};

use super::{Backend, Raw, on_every_backend};

const LONG: Duration = Duration::from_secs(60);
const GRACE: Duration = Duration::from_secs(600);
const NO_GRACE: Duration = Duration::ZERO;
const MODES: [ClaimMode; 3] = [ClaimMode::Force, ClaimMode::Open, ClaimMode::Expired];

fn task(id: &str) -> Task {
    Task::new(id, TaskKind::Classify, "rev-1", RunProfile::Normal, None)
}

fn input() -> TaskInput {
    TaskInput::new(Input::Text("some text".into()))
}

fn lease<'a>(token: &'a str, node: &'a str) -> Lease<'a> {
    Lease {
        token,
        node,
        process: "p1",
        ttl: LONG,
    }
}

fn held(id: &str, token: &str) -> Held {
    Held {
        task_id: id.into(),
        token: token.into(),
    }
}

async fn create(store: &dyn Storage, id: &str, claim: Option<(&str, &str)>, pin: Option<&str>) {
    let lease = claim.map(|(token, node)| lease(token, node));
    store
        .create_task(&task(id), &input(), None, lease.as_ref(), pin)
        .await
        .unwrap();
}

/// `id`'s row as `node` sees it in each of [`MODES`], `None` when it isn't
/// claimable in that mode.
async fn claimable(
    store: &dyn Storage, id: &str, node: &str, grace: Duration,
) -> [Option<Claimable>; 3] {
    let mut out = [None, None, None];
    for (i, mode) in MODES.into_iter().enumerate() {
        out[i] = store
            .claimable_tasks(&ClaimQuery::new(mode, node, grace, 100))
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.id == id);
    }
    out
}

/// In which of [`MODES`] `id` is claimable for `node`.
async fn claimable_in(store: &dyn Storage, id: &str, node: &str, grace: Duration) -> [bool; 3] {
    claimable(store, id, node, grace)
        .await
        .map(|row| row.is_some())
}

/// Sets `id`'s lease to have ended `ago` before now on the database clock, as
/// a holder that stopped renewing would leave it.
pub(super) async fn expire(backend: &Backend, id: &str, ago: Duration) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query(
                "UPDATE tasks SET lease_until = CAST(unixepoch('subsec') * 1000 AS INTEGER) - ?
                 WHERE id = ?",
            )
            .bind(ago.as_millis() as i64)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query("UPDATE type::record('tasks', $id) SET lease_until = time::now() - $ago")
                .bind(("id", id.to_string()))
                .bind(("ago", ago))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

/// Plants a state under the store, as another writer would.
async fn plant_state(backend: &Backend, id: &str, state: TaskState) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            sqlx::query(
                "UPDATE tasks SET state = ?1,
                     place = CASE ?1 WHEN 'deleted' THEN 'any' ELSE place END,
                     queued_at = CASE ?1 WHEN 'deleted' THEN NULL ELSE queued_at END
                 WHERE id = ?2",
            )
            .bind(state.as_str())
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        }
        Raw::Surreal { client, .. } => {
            client
                .query(
                    "UPDATE type::record('tasks', $id) SET state = $state,
                         place = IF $state = 'deleted' THEN 'any' ELSE place END,
                         queued_at = IF $state = 'deleted' THEN NONE ELSE queued_at END",
                )
                .bind(("id", id.to_string()))
                .bind(("state", state.as_str().to_string()))
                .await
                .and_then(surrealdb::IndexedResults::check)
                .unwrap();
        }
    }
}

/// The stored `changes`, `updated_at` and claim of `id`, and how many ms its
/// lease has left on the database clock (`None` without a lease).
async fn stored(backend: &Backend, id: &str) -> (i64, i64, Option<String>, Option<i64>) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_as(
            "SELECT changes, updated_at, claim,
                    lease_until - CAST(unixepoch('subsec') * 1000 AS INTEGER)
             FROM tasks WHERE id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap(),
        Raw::Surreal { client, .. } => {
            let mut resp = client
                .query(
                    "LET $t = (SELECT * FROM ONLY type::record('tasks', $id));
                     RETURN [$t.changes, $t.updated_at, $t.claim,
                             IF $t.lease_until = NONE THEN NONE
                             ELSE time::millis($t.lease_until) - time::millis(time::now()) END]",
                )
                .bind(("id", id.to_string()))
                .await
                .unwrap();
            let parts: Vec<surrealdb::types::Value> = resp.take(1).unwrap();
            (
                parts[0].clone().into_t::<i64>().unwrap(),
                parts[1].clone().into_t::<i64>().unwrap(),
                parts[2].clone().into_t::<Option<String>>().unwrap(),
                parts[3].clone().into_t::<Option<i64>>().unwrap(),
            )
        }
    }
}

/// How many `tasks` rows the backend holds.
async fn task_count(backend: &Backend) -> i64 {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
            .fetch_one(pool)
            .await
            .unwrap(),
        Raw::Surreal { client, .. } => client
            .query("RETURN count(SELECT * FROM tasks)")
            .await
            .unwrap()
            .take::<Option<i64>>(0)
            .unwrap()
            .unwrap(),
    }
}

#[tokio::test]
async fn only_surrealdb_may_have_several_mains() {
    on_every_backend(|backend| async move {
        let expected = matches!(backend.raw, Raw::Surreal { .. });
        assert_eq!(backend.store.several_mains(), expected, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_live_lease_is_taken_only_by_force() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create(store, "t1", Some(("a1", "A")), None).await;
        assert_eq!(
            claimable_in(store, "t1", "B", NO_GRACE).await,
            [true, false, false],
            "{}",
            backend.name
        );
        for mode in [ClaimMode::Open, ClaimMode::Expired] {
            assert_eq!(
                store
                    .claim_task("t1", &lease("b1", "B"), mode, NO_GRACE)
                    .await
                    .unwrap(),
                None,
                "{} {mode:?}",
                backend.name
            );
        }
        // Force takes it and counts the claim it replaces.
        assert_eq!(
            store
                .claim_task("t1", &lease("b1", "B"), ClaimMode::Force, NO_GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(1),
            "{}",
            backend.name
        );
        assert_eq!(
            stored(&backend, "t1").await.2.as_deref(),
            Some("b1"),
            "{}",
            backend.name
        );
        assert!(
            !store
                .set_task_state("t1", TaskState::Processing, Fence::Claim("a1"))
                .await
                .unwrap(),
            "{}: the forced-out runner is fenced out",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn an_expired_lease_is_taken_over_counting_an_attempt_and_fences_the_old_runner_out() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create(store, "t1", Some(("a1", "A")), None).await;
        assert!(
            store
                .set_task_state("t1", TaskState::Processing, Fence::Claim("a1"))
                .await
                .unwrap()
        );
        expire(&backend, "t1", Duration::from_secs(1)).await;
        assert_eq!(
            claimable_in(store, "t1", "B", NO_GRACE).await,
            [true, false, true],
            "{}",
            backend.name
        );
        assert_eq!(
            store
                .claim_task("t1", &lease("b1", "B"), ClaimMode::Open, NO_GRACE)
                .await
                .unwrap(),
            None,
            "{}: an expired claim isn't open",
            backend.name
        );
        assert_eq!(
            store
                .claim_task("t1", &lease("b1", "B"), ClaimMode::Expired, NO_GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(1),
            "{}: a takeover of a lapsed claim counts an attempt",
            backend.name
        );
        assert_eq!(
            store.get_task("t1").await.unwrap().unwrap().attempts,
            1,
            "{}",
            backend.name
        );
        let (_, _, claim, left) = stored(&backend, "t1").await;
        assert_eq!(claim.as_deref(), Some("b1"), "{}", backend.name);
        assert!(left.unwrap() > 50_000, "{}: {left:?}", backend.name);

        // The old runner: its writes, renewals and hand-backs are refused,
        // and none of them touches the new claim.
        assert!(
            !store
                .set_task_state("t1", TaskState::Queued, Fence::Claim("a1"))
                .await
                .unwrap(),
            "{}: a stale fence is refused",
            backend.name
        );
        assert_eq!(
            store.get_task("t1").await.unwrap().unwrap().state,
            TaskState::Processing,
            "{}",
            backend.name
        );
        assert_eq!(
            store
                .renew_claims(&[held("t1", "a1"), held("t1", "b1")], LONG)
                .await
                .unwrap(),
            [Renewal::Lost, Renewal::Held(TaskState::Processing)],
            "{}",
            backend.name
        );
        assert_eq!(
            store.release_claims(&[held("t1", "a1")]).await.unwrap(),
            0,
            "{}",
            backend.name
        );
        assert_eq!(
            stored(&backend, "t1").await.2.as_deref(),
            Some("b1"),
            "{}",
            backend.name
        );
        assert!(
            store
                .set_task_state("t1", TaskState::Queued, Fence::Claim("b1"))
                .await
                .unwrap(),
            "{}: the new runner writes",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_lease_ends_on_the_database_clock() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        let short = Lease {
            ttl: Duration::from_millis(300),
            ..lease("a1", "A")
        };
        store
            .create_plain(&task("t1"), input().input, Some(&short))
            .await;
        assert_eq!(
            claimable_in(store, "t1", "B", NO_GRACE).await,
            [true, false, false],
            "{}",
            backend.name
        );
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert_eq!(
            claimable_in(store, "t1", "B", NO_GRACE).await,
            [true, false, true],
            "{}",
            backend.name
        );
        // A renewal keeps a lease alive past its first end.
        store
            .claim_task("t1", &short, ClaimMode::Force, NO_GRACE)
            .await
            .unwrap()
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            store.renew_claims(&[held("t1", "a1")], LONG).await.unwrap(),
            [Renewal::Held(TaskState::Processing)],
            "{}",
            backend.name
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            claimable_in(store, "t1", "B", NO_GRACE).await,
            [true, false, false],
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_released_claim_is_open_at_once_and_the_next_claim_counts_no_attempt() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create(store, "t1", Some(("a1", "A")), None).await;
        create(store, "t2", Some(("a2", "A")), None).await;
        assert_eq!(
            store
                .release_claims(&[held("t1", "a1"), held("t1", "zz"), held("nope", "a1")])
                .await
                .unwrap(),
            1,
            "{}: only claims still held count",
            backend.name
        );
        assert_eq!(
            claimable_in(store, "t1", "B", NO_GRACE).await,
            [true, true, true],
            "{}",
            backend.name
        );
        assert_eq!(
            claimable_in(store, "t2", "B", NO_GRACE).await,
            [true, false, false],
            "{}: the other claim stays",
            backend.name
        );
        let (_, _, claim, _) = stored(&backend, "t1").await;
        assert_eq!(claim, None, "{}", backend.name);
        assert_eq!(
            store.renew_claims(&[held("t1", "a1")], LONG).await.unwrap(),
            [Renewal::Lost],
            "{}: a handed-back claim is no longer held",
            backend.name
        );
        assert_eq!(
            store
                .claim_task("t1", &lease("b1", "B"), ClaimMode::Open, NO_GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(0),
            "{}: no attempt for a handed-back claim",
            backend.name
        );
        // A crash after it does count.
        expire(&backend, "t1", Duration::from_secs(1)).await;
        assert_eq!(
            store
                .claim_task("t1", &lease("c1", "C"), ClaimMode::Expired, NO_GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(1),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_task_never_claimed_is_open_stale_and_claimed_without_an_attempt() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create(store, "t1", None, None).await;
        let rows = claimable(store, "t1", "B", GRACE).await;
        for (mode, row) in MODES.iter().zip(&rows) {
            let row = row.as_ref().unwrap_or_else(|| panic!("{mode:?}"));
            assert_eq!(
                (
                    row.state,
                    row.abandoned_pin.as_deref(),
                    row.pinned_here,
                    row.stale
                ),
                (TaskState::Queued, None, false, true),
                "{} {mode:?}",
                backend.name
            );
        }
        assert_eq!(
            store
                .claim_task("t1", &lease("b1", "B"), ClaimMode::Open, NO_GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(0),
            "{}",
            backend.name
        );
        let row = claimable(store, "t1", "B", NO_GRACE).await[0]
            .clone()
            .unwrap();
        assert!(!row.stale, "{}: held now", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_pinned_task_waits_for_its_node_through_the_grace_then_is_abandoned() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create(store, "t1", Some(("a1", "A")), Some("A")).await;
        expire(&backend, "t1", Duration::from_secs(5)).await;

        // Within the grace: others leave it, except by force, which reports it
        // abandoned; its own node may run it.
        let other = claimable(store, "t1", "B", GRACE).await;
        assert_eq!(
            other.clone().map(|r| r.is_some()),
            [true, false, false],
            "{}: within the grace",
            backend.name
        );
        let forced = other[0].clone().unwrap();
        assert_eq!(
            (
                forced.abandoned_pin.as_deref(),
                forced.pinned_here,
                forced.stale
            ),
            (Some("A"), false, false),
            "{}",
            backend.name
        );
        assert_eq!(
            store
                .claim_task("t1", &lease("b1", "B"), ClaimMode::Expired, GRACE)
                .await
                .unwrap(),
            None,
            "{}",
            backend.name
        );
        let own = claimable(store, "t1", "A", GRACE).await;
        assert_eq!(
            own.clone().map(|r| r.is_some()),
            [true, false, true],
            "{}: its own node",
            backend.name
        );
        let own = own[2].clone().unwrap();
        assert_eq!(
            (own.abandoned_pin, own.pinned_here, own.stale),
            (None, true, false),
            "{}",
            backend.name
        );

        // Past the grace: others may take it, and only to fail it.
        let past = Duration::from_secs(2);
        let other = claimable(store, "t1", "B", past).await;
        assert_eq!(
            other.clone().map(|r| r.is_some()),
            [true, false, true],
            "{}: past the grace",
            backend.name
        );
        let row = other[2].clone().unwrap();
        assert_eq!(
            (row.abandoned_pin.as_deref(), row.pinned_here, row.stale),
            (Some("A"), false, true),
            "{}",
            backend.name
        );
        assert_eq!(
            store
                .claim_task("t1", &lease("b1", "B"), ClaimMode::Expired, past)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(1),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn force_ignores_the_pin_and_its_grace() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create(store, "t1", Some(("a1", "A")), Some("A")).await;
        assert_eq!(
            store
                .claim_task("t1", &lease("b1", "B"), ClaimMode::Force, GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(1),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_task_whose_cancel_was_requested_is_reported_cancelled_and_its_pin_holds_nothing_back() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create(store, "t1", Some(("a1", "A")), Some("A")).await;
        assert!(store.request_cancel("t1").await.unwrap().is_stored());
        assert_eq!(
            store.renew_claims(&[held("t1", "a1")], LONG).await.unwrap(),
            [Renewal::Held(TaskState::Cancelled)],
            "{}: its runner learns of the cancel",
            backend.name
        );
        expire(&backend, "t1", Duration::from_secs(5)).await;
        let rows = claimable(store, "t1", "B", GRACE).await;
        assert_eq!(
            rows.clone().map(|r| r.is_some()),
            [true, false, true],
            "{}: finishing it reads no input",
            backend.name
        );
        let row = rows[2].clone().unwrap();
        assert_eq!(
            (row.state, row.abandoned_pin),
            (TaskState::Cancelled, None),
            "{}",
            backend.name
        );
        assert_eq!(
            store
                .claim_task("t1", &lease("b1", "B"), ClaimMode::Expired, GRACE)
                .await
                .unwrap()
                .map(|claim| claim.attempts),
            Some(1),
            "{}",
            backend.name
        );
        // The stored state is still the run's.
        assert_eq!(
            store.get_task("t1").await.unwrap().unwrap().state,
            TaskState::Queued,
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn a_finished_task_is_never_claimable_but_its_claim_still_renews() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        for (id, state) in [
            ("t1", TaskState::Completed),
            ("t2", TaskState::Failed),
            ("t3", TaskState::Cancelled),
            ("t4", TaskState::Deleted),
        ] {
            create(store, id, Some((id, "A")), None).await;
            plant_state(&backend, id, state).await;
            expire(&backend, id, Duration::from_secs(1)).await;
            assert_eq!(
                claimable_in(store, id, "B", NO_GRACE).await,
                [false, false, false],
                "{} {state:?}",
                backend.name
            );
            for mode in MODES {
                assert_eq!(
                    store
                        .claim_task(id, &lease("b", "B"), mode, NO_GRACE)
                        .await
                        .unwrap(),
                    None,
                    "{} {state:?} {mode:?}",
                    backend.name
                );
            }
            assert_eq!(
                store.renew_claims(&[held(id, id)], LONG).await.unwrap(),
                [Renewal::Held(state)],
                "{} {state:?}",
                backend.name
            );
        }
    })
    .await;
}

#[tokio::test]
async fn claiming_an_unknown_task_takes_nothing_and_creates_nothing() {
    on_every_backend(|backend| async move {
        for mode in MODES {
            assert_eq!(
                backend
                    .store
                    .claim_task("nope", &lease("b", "B"), mode, NO_GRACE)
                    .await
                    .unwrap(),
                None,
                "{} {mode:?}",
                backend.name
            );
        }
        assert_eq!(
            backend.store.renew_claims(&[], LONG).await.unwrap(),
            [],
            "{}",
            backend.name
        );
        assert_eq!(backend.store.release_claims(&[]).await.unwrap(), 0);
        assert_eq!(task_count(&backend).await, 0, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn renewing_reports_each_claim_in_order_and_is_not_a_change() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        create(store, "t1", Some(("a1", "A")), None).await;
        create(store, "t2", Some(("a2", "A")), None).await;
        assert!(
            store
                .set_task_state("t2", TaskState::Processing, Fence::Claim("a2"))
                .await
                .unwrap()
        );
        expire(&backend, "t1", Duration::from_secs(1)).await;
        let before = stored(&backend, "t1").await;
        let task_before = store.get_task("t1").await.unwrap().unwrap();
        // Whole seconds: wait for the next one, so a touched `updated_at`
        // would show.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(
            store
                .renew_claims(
                    &[
                        held("t1", "a1"),
                        held("t1", "b1"),
                        held("nope", "a1"),
                        held("t2", "a2"),
                    ],
                    LONG
                )
                .await
                .unwrap(),
            [
                Renewal::Held(TaskState::Queued),
                Renewal::Lost,
                Renewal::Lost,
                Renewal::Held(TaskState::Processing),
            ],
            "{}",
            backend.name
        );
        let after = stored(&backend, "t1").await;
        assert_eq!(
            (after.0, after.1, after.2.as_deref()),
            (before.0, before.1, Some("a1")),
            "{}: `changes` and `updated_at` stay",
            backend.name
        );
        assert!(after.3.unwrap() > 50_000, "{}: {after:?}", backend.name);
        assert_eq!(
            store.get_task("t1").await.unwrap().unwrap(),
            task_before,
            "{}",
            backend.name
        );
        assert_eq!(
            claimable_in(store, "t1", "B", NO_GRACE).await,
            [true, false, false],
            "{}: a renewed lease is live again",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn many_claims_renew_and_release_in_one_call() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        // More than one statement batch on SurrealDB.
        let ids: Vec<String> = (0..70).map(|i| format!("t{i:02}")).collect();
        for id in &ids {
            create(store, id, Some((id, "A")), None).await;
        }
        let all: Vec<Held> = ids.iter().map(|id| held(id, id)).collect();
        let renewed = store.renew_claims(&all, LONG).await.unwrap();
        assert_eq!(
            renewed,
            vec![Renewal::Held(TaskState::Queued); 70],
            "{}",
            backend.name
        );
        assert_eq!(
            store.release_claims(&all).await.unwrap(),
            70,
            "{}",
            backend.name
        );
        assert_eq!(
            store.renew_claims(&all, LONG).await.unwrap(),
            vec![Renewal::Lost; 70],
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn claimable_tasks_go_oldest_first_page_and_skip() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        for id in ["t3", "t1", "t2", "t4"] {
            create(store, id, None, None).await;
        }
        // Planted creation times: t2 and t3 share one, ordered by id.
        for (id, created_at) in [("t1", 30), ("t2", 10), ("t3", 10), ("t4", 20)] {
            match &backend.raw {
                Raw::Sqlite { pool, .. } => {
                    sqlx::query("UPDATE tasks SET created_at = ? WHERE id = ?")
                        .bind(created_at)
                        .bind(id)
                        .execute(pool)
                        .await
                        .unwrap();
                }
                Raw::Surreal { client, .. } => {
                    client
                        .query("UPDATE type::record('tasks', $id) SET created_at = $at")
                        .bind(("id", id.to_string()))
                        .bind(("at", created_at))
                        .await
                        .and_then(surrealdb::IndexedResults::check)
                        .unwrap();
                }
            }
        }
        let ids = |rows: Vec<Claimable>| rows.into_iter().map(|c| c.id).collect::<Vec<_>>();
        for mode in MODES {
            assert_eq!(
                ids(store
                    .claimable_tasks(&ClaimQuery::new(mode, "B", NO_GRACE, 100))
                    .await
                    .unwrap()),
                ["t2", "t3", "t4", "t1"],
                "{} {mode:?}",
                backend.name
            );
        }
        let first = store
            .claimable_tasks(&ClaimQuery::new(ClaimMode::Expired, "B", NO_GRACE, 2))
            .await
            .unwrap();
        assert_eq!(ids(first.clone()), ["t2", "t3"], "{}", backend.name);
        let cursor = TaskCursor {
            created_at: first[1].created_at,
            id: first[1].id.clone(),
        };
        assert_eq!(
            ids(store
                .claimable_tasks(&ClaimQuery {
                    after: Some(cursor),
                    ..ClaimQuery::new(ClaimMode::Expired, "B", NO_GRACE, 100)
                })
                .await
                .unwrap()),
            ["t4", "t1"],
            "{}",
            backend.name
        );
        assert_eq!(
            ids(store
                .claimable_tasks(&ClaimQuery {
                    unrunnable: vec!["t3".to_string(), "t1".to_string()],
                    ..ClaimQuery::new(ClaimMode::Open, "B", NO_GRACE, 100)
                })
                .await
                .unwrap()),
            ["t2", "t4"],
            "{}",
            backend.name
        );
        assert_eq!(
            ids(store
                .claimable_tasks(&ClaimQuery::new(ClaimMode::Open, "B", NO_GRACE, 0))
                .await
                .unwrap()),
            ["t2"],
            "{}: a limit of 0 reads one",
            backend.name
        );
    })
    .await;
}

/// Each of `stores` claims `id` at the same moment, each with its own token;
/// asserts that exactly one wins and holds it.
async fn claim_concurrently(backend: &Backend, stores: Vec<Arc<dyn Storage>>, id: &str) {
    let claims = stores.into_iter().enumerate().map(|(i, store)| {
        let id = id.to_string();
        tokio::spawn(async move {
            let token = format!("r{i}");
            let lease = Lease {
                token: &token,
                node: "R",
                process: "p1",
                ttl: LONG,
            };
            store
                .claim_task(&id, &lease, ClaimMode::Expired, NO_GRACE)
                .await
                .map(|attempts| attempts.map(|_| token.clone()))
        })
    });
    let results: Vec<_> = futures::future::join_all(claims)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let winners: Vec<&String> = results
        .iter()
        .filter_map(|r| r.as_ref().ok().and_then(Option::as_ref))
        .collect();
    assert_eq!(winners.len(), 1, "{} {results:?}", backend.name);
    for result in &results {
        if let Err(e) = result {
            panic!("{}: a claim failed: {e}", backend.name);
        }
    }
    assert_eq!(
        stored(backend, id).await.2.as_ref(),
        Some(winners[0]),
        "{}",
        backend.name
    );
    assert_eq!(
        backend.store.get_task(id).await.unwrap().unwrap().attempts,
        1,
        "{}: one takeover, one attempt",
        backend.name
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_claims_of_one_task_have_exactly_one_winner() {
    on_every_backend(|backend| async move {
        for round in 0..3 {
            let id = format!("t{round}");
            create(&*backend.store, &id, Some(("a", "A")), None).await;
            expire(&backend, &id, Duration::from_secs(1)).await;
            let stores = (0..6).map(|_| backend.store.clone()).collect();
            claim_concurrently(&backend, stores, &id).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn surreal_instances_claiming_one_task_together_have_exactly_one_winner() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let backend = super::Backend::surreal(&scratch);
            let mut stores: Vec<Arc<dyn Storage>> = Vec::new();
            for _ in 0..6 {
                stores.push(Arc::new(
                    SurrealStorage::connect(&scratch.config()).await.unwrap(),
                ));
            }
            for round in 0..3 {
                let id = format!("t{round}");
                create(&*backend.store, &id, Some(("a", "A")), None).await;
                expire(&backend, &id, Duration::from_secs(1)).await;
                claim_concurrently(&backend, stores.clone(), &id).await;
            }
        })
        .await;
}

#[tokio::test]
async fn a_claimer_reads_the_tasks_pinned_revision_and_input_after_a_takeover() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        let mut pinned = task("t1");
        pinned.revision = "plan-hash-1".into();
        let given = TaskInput {
            input: Input::Image(Url {
                main: "https://example.com/a.jpg".into(),
                fallback: None,
            })
            .into(),
            passthrough: BTreeMap::from([("trace".to_string(), "x-1".to_string())]),
        };
        store
            .create_task(&pinned, &given, None, Some(&lease("a1", "A")), None)
            .await
            .unwrap();
        expire(&backend, "t1", Duration::from_secs(1)).await;
        store
            .claim_task("t1", &lease("b1", "B"), ClaimMode::Expired, NO_GRACE)
            .await
            .unwrap()
            .unwrap();
        let read = store.get_task("t1").await.unwrap().unwrap();
        assert_eq!(read.revision, "plan-hash-1", "{}", backend.name);
        assert_eq!(read.attempts, 1, "{}", backend.name);
        assert!(read.results.is_empty(), "{}", backend.name);
        assert_eq!(
            store.task_input("t1").await.unwrap(),
            Some(given),
            "{}",
            backend.name
        );
    })
    .await;
}
