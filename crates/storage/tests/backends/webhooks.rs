use std::time::Duration;

use apollo_domain::{ItemState, TaskError};
use apollo_storage::{ClaimMode, Delivery, Fence, PendingWebhook, Storage};

use crate::{CLAIM, OPEN, sample_task};

/// Whether `items` has `task_id`'s item 0.
pub(super) fn has(items: &[PendingWebhook], task_id: &str) -> bool {
    items
        .iter()
        .any(|p| p.task_id == task_id && p.item_index == 0)
}

/// Finished-webhook delivery claims.
pub(super) async fn exercise_webhook_claims(store: &dyn Storage) {
    let ttl = Duration::from_secs(30);
    // Settle what the other exercises left pending (a Force claim takes any).
    for p in store
        .claim_pending_webhooks("sweep", None, ClaimMode::Force, ttl, 1000)
        .await
        .unwrap()
    {
        assert!(
            store
                .mark_webhook_delivered(&p.task_id, p.item_index, "sweep")
                .await
                .unwrap()
        );
    }
    assert!(store.items_pending_webhook().await.unwrap().is_empty());

    let finish = |id: &'static str, delivery: Delivery<'static>| async move {
        store
            .create_task(&sample_task(id), None, None)
            .await
            .unwrap();
        assert!(
            store
                .set_item_state(
                    id,
                    0,
                    ItemState::Completed,
                    None,
                    Fence::Unchecked,
                    delivery
                )
                .await
                .unwrap()
        );
    };

    // (1) A finishing write's claim: listed as pending, but others take it
    // only by force.
    finish("W1", CLAIM).await;
    assert!(has(&store.items_pending_webhook().await.unwrap(), "W1"));
    for mode in [ClaimMode::Open, ClaimMode::Expired] {
        let got = store
            .claim_pending_webhooks("n2/p2", Some("t://x"), mode, ttl, 1000)
            .await
            .unwrap();
        assert!(!has(&got, "W1"), "{mode:?} took a live claim");
    }
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Force, ttl, 1000)
        .await
        .unwrap();
    assert!(has(&got, "W1"));

    // (2) A lapsed claim: Expired takes it, Open doesn't.
    let short = Delivery::Claim {
        holder: "n1/p1",
        target: "t://x",
        ttl: Duration::from_millis(50),
    };
    finish("W2", short).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Open, ttl, 1000)
        .await
        .unwrap();
    assert!(!has(&got, "W2"), "Open took a lapsed claim");
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Expired, ttl, 1000)
        .await
        .unwrap();
    assert!(has(&got, "W2"), "Expired left a lapsed claim");

    // (3) Only for its receiver, or for any; a row for any receiver goes to
    // every one.
    finish("W3", short).await;
    finish("W3b", OPEN).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://y"), ClaimMode::Expired, ttl, 1000)
        .await
        .unwrap();
    assert!(!has(&got, "W3"), "another receiver's event");
    assert!(has(&got, "W3b"), "an event for any receiver");
    let got = store
        .claim_pending_webhooks("n2/p2", None, ClaimMode::Expired, ttl, 1000)
        .await
        .unwrap();
    assert!(has(&got, "W3"), "a claim for any receiver");

    // (4) Only the holder marks it delivered.
    finish("W4", CLAIM).await;
    assert!(
        !store
            .mark_webhook_delivered("W4", 0, "n2/p2")
            .await
            .unwrap()
    );
    assert!(has(&store.items_pending_webhook().await.unwrap(), "W4"));
    assert!(
        store
            .mark_webhook_delivered("W4", 0, "n1/p1")
            .await
            .unwrap()
    );
    assert!(!has(&store.items_pending_webhook().await.unwrap(), "W4"));
    assert!(
        !store
            .mark_webhook_delivered("W4", 0, "n1/p1")
            .await
            .unwrap(),
        "marked twice"
    );

    // (5) A claim handed back is anyone's.
    finish("W5", CLAIM).await;
    assert!(!store.release_webhook_claim("W5", 0, "n2/p2").await.unwrap());
    assert!(store.release_webhook_claim("W5", 0, "n1/p1").await.unwrap());
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Open, ttl, 1000)
        .await
        .unwrap();
    assert!(has(&got, "W5"), "a handed-back claim");

    // (6) Renewing says whether the claim is still held.
    finish("W6", CLAIM).await;
    let w6 = [PendingWebhook {
        task_id: "W6".into(),
        item_index: 0,
    }];
    assert_eq!(
        store.renew_webhook_claims("n1/p1", &w6, ttl).await.unwrap(),
        [true]
    );
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Force, ttl, 1000)
        .await
        .unwrap();
    assert!(has(&got, "W6"));
    assert_eq!(
        store.renew_webhook_claims("n1/p1", &w6, ttl).await.unwrap(),
        [false]
    );
    assert_eq!(
        store.renew_webhook_claims("n2/p2", &w6, ttl).await.unwrap(),
        [true]
    );

    // (7) Webhooks off: nothing is kept to send.
    finish("W7", Delivery::Off).await;
    assert!(!has(&store.items_pending_webhook().await.unwrap(), "W7"));
    let got = store
        .claim_pending_webhooks("n2/p2", None, ClaimMode::Force, ttl, 1000)
        .await
        .unwrap();
    assert!(!has(&got, "W7"));

    // (8) A write that doesn't finish the item lists nothing pending, and the
    // finishing write's delivery is what counts.
    store
        .create_task(&sample_task("W8"), None, None)
        .await
        .unwrap();
    assert!(
        store
            .set_item_state(
                "W8",
                0,
                ItemState::Processing,
                None,
                Fence::Unchecked,
                CLAIM
            )
            .await
            .unwrap()
    );
    assert!(!has(&store.items_pending_webhook().await.unwrap(), "W8"));
    assert!(
        store
            .set_item_state(
                "W8",
                0,
                ItemState::Failed,
                None,
                Fence::Unchecked,
                Delivery::Open {
                    target: Some("t://x")
                }
            )
            .await
            .unwrap()
    );
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Open, ttl, 1000)
        .await
        .unwrap();
    assert!(
        has(&got, "W8"),
        "unclaimed: the earlier write claimed nothing"
    );

    // set_item_failed records it too.
    store
        .create_task(&sample_task("W8b"), None, None)
        .await
        .unwrap();
    let err = TaskError::fetch("fetch failed");
    assert!(
        store
            .set_item_failed("W8b", 0, &err, &[], Fence::Unchecked, CLAIM)
            .await
            .unwrap()
    );
    let got = store
        .claim_pending_webhooks("n2/p2", Some("t://x"), ClaimMode::Expired, ttl, 1000)
        .await
        .unwrap();
    assert!(!has(&got, "W8b"), "a failed item's live claim");
    assert!(
        store
            .mark_webhook_delivered("W8b", 0, "n1/p1")
            .await
            .unwrap()
    );

    // (10) At most `limit` at a time.
    finish("W10a", OPEN).await;
    finish("W10b", OPEN).await;
    let got = store
        .claim_pending_webhooks("n3/p3", None, ClaimMode::Open, ttl, 1)
        .await
        .unwrap();
    assert_eq!(got.len(), 1, "{got:?}");
    let more = store
        .claim_pending_webhooks("n3/p3", None, ClaimMode::Open, ttl, 1000)
        .await
        .unwrap();
    assert!(
        has(&more, "W10a") != has(&got, "W10a"),
        "the other one, next"
    );

    // (9) Concurrent claimers: at most one gets it (a conflict is not a claim).
    finish("W9", OPEN).await;
    let (x, y, z) = tokio::join!(
        store.claim_pending_webhooks("c1", None, ClaimMode::Open, ttl, 1000),
        store.claim_pending_webhooks("c2", None, ClaimMode::Open, ttl, 1000),
        store.claim_pending_webhooks("c3", None, ClaimMode::Open, ttl, 1000),
    );
    let winners = [x, y, z]
        .into_iter()
        .filter(|r| r.as_ref().is_ok_and(|got| has(got, "W9")))
        .count();
    assert!(winners <= 1, "{winners} claimers got W9");
}
