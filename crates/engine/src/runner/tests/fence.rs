//! The claim fence stopping a run that lost its claim.

use std::sync::Arc;
use std::time::Duration;

use apollo_domain::MediaKind;
use apollo_domain::task::StepState;
use apollo_storage::store::Storage;
use apollo_storage::{ClaimMode, Fence, Lease};

use super::fixture::{TOKEN, configured, lease, planted, ppm, run, stored, three_stages, upload};
use crate::runner::RunEnd;
use crate::testing::config::GATED;
use crate::testing::live::TinyLive;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_fence_stops_the_run_before_it_writes() {
    let tiny = TinyLive::new(GATED);
    let plan = configured(&tiny, "gated");
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let input = upload(&tiny, "stale.ppm", &ppm(8, 8, 0), MediaKind::Image);
        let task = planted(store.as_ref(), "t-stale", &plan, input).await;

        let end = run(store.as_ref(), &tiny, &task, Fence::Claim("another-claim")).await;

        assert_eq!(end.unwrap(), RunEnd::Lost);
        assert!(stored(store.as_ref(), "t-stale").await.is_empty());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claim_taken_over_mid_run_stops_the_run_at_its_next_write() {
    let tiny = TinyLive::new(&three_stages(1.0));
    let plan = configured(&tiny, "p");
    let scratch = Scratch::sqlite().await;
    let (stalled, gate) = Stalled::new(scratch.store());
    let store: Arc<dyn Storage> = Arc::new(stalled);
    let input = upload(&tiny, "lost.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-lost", &plan, input).await;
    // Once stage 1 is marked running, the store stalls while another
    // instance takes the task over.
    gate.shut_after("write_batch", false);
    let take_over = async {
        while !gate.is_shut() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let taken = Lease {
            token: "claim-2",
            ..lease()
        };
        let claimed = scratch
            .store()
            .claim_task("t-lost", &taken, ClaimMode::Force, Duration::ZERO)
            .await
            .unwrap();
        assert!(claimed.is_some());
        gate.open();
    };

    let (end, ()) = tokio::join!(
        run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)),
        take_over
    );

    assert_eq!(end.unwrap(), RunEnd::Lost);
    let results = stored(store.as_ref(), "t-lost").await;
    assert_eq!(results.len(), 2, "{results:?}");
    for step in ["first", "other"] {
        assert_eq!(results[step].state, StepState::Running, "{step}");
    }
}
