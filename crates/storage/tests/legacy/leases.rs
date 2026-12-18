use std::time::{Duration, SystemTime};

use apollo_domain::{
    Classification, ItemState, ModelOutput, ModelResult, ModelState, SystemTimeExt, TaskError,
    TaskState,
};
use apollo_storage::{ClaimMode, Fence, Held, Lease, Renewal, Storage, TaskCursor};

use crate::{OPEN, lease, sample_task};

/// How claimable `id` is for `node`, per mode: (Force, Open, Expired), each
/// `None` (not claimable) or `Some(abandoned pin)`.
pub(super) async fn claimable(
    store: &dyn Storage, id: &str, node: &str, grace: Duration,
) -> [Option<Option<String>>; 3] {
    let mut out = [None, None, None];
    for (i, mode) in [ClaimMode::Force, ClaimMode::Open, ClaimMode::Expired]
        .into_iter()
        .enumerate()
    {
        let rows = store
            .claimable_tasks(mode, node, &[], grace, None, 100)
            .await
            .unwrap();
        out[i] = rows
            .into_iter()
            .find(|c| c.id == id)
            .map(|c| c.abandoned_pin);
    }
    out
}

/// The lease contract: claims on the database clock, fences, renewals,
/// releases, attempts, pins.
pub(super) async fn exercise_leases(store: &dyn Storage) {
    const SHORT: Duration = Duration::from_millis(300);
    const PAST_SHORT: Duration = Duration::from_millis(450);
    const LONG: Duration = Duration::from_secs(60);
    let none = Duration::ZERO;
    let held = |id: &str, token: &str| Held {
        task_id: id.into(),
        token: token.into(),
    };

    // A claimed task: claimable by nobody while its lease lives, except by
    // force; its runner's writes need its token.
    store
        .create_task(&sample_task("L1"), Some(&lease("a1", "A", LONG)), None)
        .await
        .unwrap();
    assert_eq!(
        claimable(store, "L1", "B", none).await,
        [Some(None), None, None]
    );
    assert_eq!(
        store
            .claim_task("L1", &lease("b1", "B", LONG), ClaimMode::Expired, none)
            .await
            .unwrap(),
        None,
        "a live lease isn't taken over"
    );
    assert!(
        !store
            .set_task_state("L1", TaskState::Processing, Fence::Claim("b1"))
            .await
            .unwrap(),
        "fenced out"
    );
    assert!(
        store
            .set_task_state("L1", TaskState::Processing, Fence::Claim("a1"))
            .await
            .unwrap()
    );
    let err = TaskError::fetch("x");
    let general = ["general".to_string()];
    let done = ModelResult::done(ModelOutput::Classification(Classification::default()));
    for fence in [Fence::Claim("b1"), Fence::Claim("a1")] {
        let ours = fence == Fence::Claim("a1");
        assert_eq!(
            store
                .set_item_state("L1", 0, ItemState::Processing, None, fence, OPEN)
                .await
                .unwrap(),
            ours,
            "{fence:?}"
        );
        assert_eq!(
            store
                .upsert_model_result("L1", 0, "general", &done, fence)
                .await
                .unwrap(),
            ours,
            "{fence:?}"
        );
        assert_eq!(
            store.set_item_retries("L1", 0, 1, fence).await.unwrap(),
            ours,
            "{fence:?}"
        );
        assert_eq!(
            store
                .set_item_content_hash("L1", 0, "cd34", fence)
                .await
                .unwrap(),
            ours,
            "{fence:?}"
        );
        assert_eq!(
            store
                .set_item_stopped_by("L1", 0, Some("general"), fence)
                .await
                .unwrap(),
            ours,
            "{fence:?}"
        );
        assert_eq!(
            store
                .set_item_pipeline_revision("L1", 0, "pl1:x", fence)
                .await
                .unwrap(),
            ours,
            "{fence:?}"
        );
    }
    assert!(
        !store
            .set_item_failed("L1", 0, &err, &general, Fence::Claim("b1"), OPEN)
            .await
            .unwrap()
    );
    let l1 = store.get_task("L1").await.unwrap().unwrap();
    assert_eq!(l1.items[0].state, ItemState::Processing);
    assert_eq!(l1.items[0].results["general"].state, ModelState::Done);
    assert_eq!(l1.items[0].retries, 1);

    // Renewing: by id and token only, and not a change to the task. Times
    // are whole seconds: wait for the next one, so a touched `updated_at`
    // would show.
    let second = SystemTime::now().unix_secs();
    while SystemTime::now().unix_secs() == second {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        store
            .renew_claims(
                &[held("L1", "a1"), held("L1", "b1"), held("nope", "a1")],
                LONG
            )
            .await
            .unwrap(),
        [
            Renewal::Held(TaskState::Processing),
            Renewal::Lost,
            Renewal::Lost
        ]
    );
    let renewed = store.get_task("L1").await.unwrap().unwrap();
    assert_eq!(renewed.updated_at, l1.updated_at);
    assert_eq!(renewed, l1);

    // An expired lease: taken over, counting an attempt, and the old runner
    // is fenced out.
    store
        .create_task(&sample_task("L2"), Some(&lease("a2", "A", SHORT)), None)
        .await
        .unwrap();
    assert_eq!(
        claimable(store, "L2", "B", none).await,
        [Some(None), None, None]
    );
    tokio::time::sleep(PAST_SHORT).await;
    assert_eq!(
        claimable(store, "L2", "B", none).await,
        [Some(None), None, Some(None)]
    );
    assert_eq!(
        store
            .claim_task("L2", &lease("b2", "B", LONG), ClaimMode::Open, none)
            .await
            .unwrap(),
        None,
        "an expired claim isn't open"
    );
    assert_eq!(
        store
            .claim_task("L2", &lease("b2", "B", LONG), ClaimMode::Expired, none)
            .await
            .unwrap(),
        Some(1),
        "a takeover of a lapsed claim counts an attempt"
    );
    assert_eq!(
        store
            .renew_claims(&[held("L2", "a2"), held("L2", "b2")], LONG)
            .await
            .unwrap(),
        [Renewal::Lost, Renewal::Held(TaskState::Queued)]
    );
    assert!(
        !store
            .set_task_state("L2", TaskState::Failed, Fence::Claim("a2"))
            .await
            .unwrap()
    );

    // Released: open at once, and the next claim counts nothing.
    assert_eq!(
        store
            .release_claims(&[held("L2", "b2"), held("L2", "a2")])
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        claimable(store, "L2", "C", none).await,
        [Some(None), Some(None), Some(None)]
    );
    assert_eq!(
        store
            .claim_task("L2", &lease("c2", "C", LONG), ClaimMode::Open, none)
            .await
            .unwrap(),
        Some(1),
        "no attempt for a handed-back claim"
    );
    // Force takes even a live lease, and counts the claim it replaces.
    assert_eq!(
        store
            .claim_task("L2", &lease("d2", "D", LONG), ClaimMode::Force, none)
            .await
            .unwrap(),
        Some(2)
    );

    // Never claimed (stored before leases): open, and no attempt.
    store
        .create_task(&sample_task("L3"), None, None)
        .await
        .unwrap();
    assert_eq!(
        claimable(store, "L3", "B", none).await,
        [Some(None), Some(None), Some(None)]
    );
    assert_eq!(
        store
            .claim_task("L3", &lease("b3", "B", LONG), ClaimMode::Open, none)
            .await
            .unwrap(),
        Some(0)
    );

    // Pinned to node A: others leave it until A's lease ended more than the
    // grace ago, then may only fail it; A itself may run it.
    store
        .create_task(
            &sample_task("L4"),
            Some(&lease("a4", "A", SHORT)),
            Some("A"),
        )
        .await
        .unwrap();
    tokio::time::sleep(PAST_SHORT).await;
    assert_eq!(
        claimable(store, "L4", "B", LONG).await,
        [Some(Some("A".into())), None, None],
        "within the grace"
    );
    assert_eq!(
        claimable(store, "L4", "A", LONG).await,
        [Some(None), None, Some(None)],
        "its own node"
    );
    assert_eq!(
        store
            .claim_task("L4", &lease("b4", "B", LONG), ClaimMode::Expired, LONG)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        claimable(store, "L4", "B", none).await,
        [Some(Some("A".into())), None, Some(Some("A".into()))],
        "past the grace"
    );
    let row = |rows: Vec<apollo_storage::Claimable>, id: &str| {
        rows.into_iter().find(|c| c.id == id).expect("listed")
    };
    let own = row(
        store
            .claimable_tasks(ClaimMode::Force, "A", &[], LONG, None, 100)
            .await
            .unwrap(),
        "L4",
    );
    assert_eq!(
        (own.pinned_here, own.stale),
        (true, false),
        "its own, within the grace"
    );
    let other = row(
        store
            .claimable_tasks(ClaimMode::Force, "B", &[], none, None, 100)
            .await
            .unwrap(),
        "L4",
    );
    assert_eq!(
        (other.pinned_here, other.stale),
        (false, true),
        "another's, past the grace"
    );
    assert!(
        store
            .claim_task("L4", &lease("b4", "B", LONG), ClaimMode::Expired, none)
            .await
            .unwrap()
            .is_some()
    );

    // Pinned and cancelled: finishing it reads no input, so the pin doesn't
    // hold it back, and it isn't reported abandoned.
    store
        .create_task(
            &sample_task("L7"),
            Some(&lease("a7", "A", SHORT)),
            Some("A"),
        )
        .await
        .unwrap();
    assert!(store.cancel_task_if_active("L7").await.unwrap());
    tokio::time::sleep(PAST_SHORT).await;
    assert_eq!(
        claimable(store, "L7", "B", LONG).await,
        [Some(None), None, Some(None)]
    );
    assert!(
        store
            .claim_task("L7", &lease("b7", "B", LONG), ClaimMode::Expired, LONG)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .set_item_state(
                "L7",
                0,
                ItemState::Cancelled,
                None,
                Fence::Claim("b7"),
                OPEN
            )
            .await
            .unwrap()
    );

    // Stored before leases: stale (nobody has held it since).
    store
        .create_task(&sample_task("L8"), None, None)
        .await
        .unwrap();
    let legacy = row(
        store
            .claimable_tasks(ClaimMode::Force, "B", &[], LONG, None, 100)
            .await
            .unwrap(),
        "L8",
    );
    assert_eq!((legacy.pinned_here, legacy.stale), (false, true));

    // A cancelled task is claimable while it has unfinished items (to finish
    // them), and not once they are.
    store
        .create_task(&sample_task("L5"), Some(&lease("a5", "A", SHORT)), None)
        .await
        .unwrap();
    assert!(store.cancel_task_if_active("L5").await.unwrap());
    tokio::time::sleep(PAST_SHORT).await;
    assert_eq!(
        claimable(store, "L5", "B", none).await,
        [Some(None), None, Some(None)]
    );
    let rows = store
        .claimable_tasks(ClaimMode::Expired, "B", &[], none, None, 100)
        .await
        .unwrap();
    assert_eq!(
        rows.iter().find(|c| c.id == "L5").map(|c| c.state),
        Some(TaskState::Cancelled)
    );
    assert!(
        store
            .set_item_state(
                "L5",
                0,
                ItemState::Cancelled,
                None,
                Fence::Claim("a5"),
                OPEN
            )
            .await
            .unwrap()
    );
    assert_eq!(claimable(store, "L5", "B", none).await, [None, None, None]);
    assert_eq!(
        store
            .claim_task("L5", &lease("b5", "B", LONG), ClaimMode::Expired, none)
            .await
            .unwrap(),
        None
    );

    // Skipped ids, oldest first, and paging.
    let all = store
        .claimable_tasks(ClaimMode::Force, "B", &[], none, None, 100)
        .await
        .unwrap();
    let ids: Vec<&str> = all.iter().map(|c| c.id.as_str()).collect();
    assert!(ids.windows(2).all(|w| {
        let (a, b) = (
            &all[ids.iter().position(|x| x == &w[0]).unwrap()],
            &all[ids.iter().position(|x| x == &w[1]).unwrap()],
        );
        (a.created_at, &a.id) < (b.created_at, &b.id)
    }));
    let skipped = store
        .claimable_tasks(ClaimMode::Force, "B", &["L1".to_string()], none, None, 100)
        .await
        .unwrap();
    assert!(!skipped.iter().any(|c| c.id == "L1"));
    assert_eq!(skipped.len() + 1, all.len());
    let first = store
        .claimable_tasks(ClaimMode::Force, "B", &[], none, None, 1)
        .await
        .unwrap();
    let cursor = TaskCursor {
        created_at: first[0].created_at,
        id: first[0].id.clone(),
    };
    let rest = store
        .claimable_tasks(ClaimMode::Force, "B", &[], none, Some(&cursor), 100)
        .await
        .unwrap();
    assert_eq!(
        std::iter::once(first[0].id.clone())
            .chain(rest.iter().map(|c| c.id.clone()))
            .collect::<Vec<_>>(),
        all.iter().map(|c| c.id.clone()).collect::<Vec<_>>()
    );

    // Racing claimers: exactly one wins.
    store
        .create_task(&sample_task("L6"), Some(&lease("a6", "A", SHORT)), None)
        .await
        .unwrap();
    tokio::time::sleep(PAST_SHORT).await;
    let tokens: Vec<String> = (0..6).map(|i| format!("r{i}")).collect();
    let claims = futures_lite_join(store, &tokens).await;
    assert_eq!(
        claims.iter().filter(|c| c.is_some()).count(),
        1,
        "{claims:?}"
    );
}

/// Each token tries to claim L6 at the same moment.
async fn futures_lite_join(store: &dyn Storage, tokens: &[String]) -> Vec<Option<u32>> {
    let leases: Vec<Lease<'_>> = tokens
        .iter()
        .map(|t| lease(t, "R", Duration::from_secs(60)))
        .collect();
    let mut claims = Vec::new();
    for chunk in leases.chunks(3) {
        let (x, y, z) = tokio::join!(
            store.claim_task("L6", &chunk[0], ClaimMode::Expired, Duration::ZERO),
            store.claim_task("L6", &chunk[1], ClaimMode::Expired, Duration::ZERO),
            store.claim_task("L6", &chunk[2], ClaimMode::Expired, Duration::ZERO),
        );
        for r in [x, y, z] {
            // A conflicting claim may fail outright: it didn't take the task.
            claims.push(r.ok().flatten());
        }
    }
    claims
}
