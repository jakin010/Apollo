//! `stop_if` gating the later stages.

use apollo_domain::MediaKind;
use apollo_domain::task::{SkipReason, StepState};
use apollo_storage::Fence;

use super::fixture::{
    TOKEN, classification, configured, name, planted, ppm, run, stored, three_stages, upload,
};
use crate::runner::RunEnd;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;

fn gated_by(step: &str) -> StepState {
    StepState::Skipped(SkipReason::Gated { by: name(step) })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fired_stop_if_skips_every_later_stage_as_gated_by_its_step() {
    let tiny = TinyLive::new(&three_stages(0.01));
    let plan = configured(&tiny, "p");
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let input = upload(&tiny, "gate.ppm", &ppm(8, 8, 0), MediaKind::Image);
        let task = planted(store.as_ref(), "t-gate", &plan, input).await;

        let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

        assert_eq!(
            end.unwrap(),
            RunEnd::Done {
                stopped_by: Some(name("first"))
            }
        );
        let results = stored(store.as_ref(), "t-gate").await;
        assert_eq!(results["first"].state, StepState::Done);
        assert_eq!(results["other"].state, StepState::Done);
        for later in ["second", "third"] {
            assert_eq!(results[later].state, gated_by("first"), "{later}");
            assert_eq!(results[later].value, None, "{later}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_if_that_does_not_fire_lets_the_later_stages_run() {
    let tiny = TinyLive::new(&three_stages(1.0));
    let plan = configured(&tiny, "p");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = upload(&tiny, "open.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let task = planted(store.as_ref(), "t-open", &plan, input).await;

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    let results = stored(store.as_ref(), "t-open").await;
    let score = classification(&results["first"]).predictions[0].score;
    assert!(score < 1.0, "label 1 stays under the threshold: {score}");
    for step in ["first", "other", "second", "third"] {
        assert_eq!(results[step].state, StepState::Done, "{step}");
    }
}
