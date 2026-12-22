use std::time::Duration;

use crate::lifecycle::{Lifecycle, Phase, Step};

#[tokio::test]
async fn phases_only_move_forward() {
    let lc = Lifecycle::new();
    assert_eq!(lc.phase(), Phase::Starting(Step::OpeningDatabase));
    assert!(!lc.ready() && lc.taking_work());

    lc.starting(Step::RecoveringTasks);
    let recovering = lc.since();
    // An earlier step is no step back.
    lc.starting(Step::ConfiguringAuth);
    assert_eq!(lc.phase(), Phase::Starting(Step::RecoveringTasks));
    assert_eq!(lc.since(), recovering);

    lc.serving();
    assert!(lc.ready() && lc.taking_work());
    assert!(lc.since() >= recovering);
    lc.starting(Step::LoadingModels);
    assert_eq!(lc.phase(), Phase::Serving);

    assert!(lc.drain());
    assert!(!lc.ready() && !lc.taking_work());
    // A second signal: already draining.
    assert!(!lc.drain());
    lc.serving();
    assert_eq!(lc.phase(), Phase::Draining);

    let mut rx = lc.subscribe();
    lc.stopping();
    assert!(rx.has_changed().unwrap());
    assert_eq!(*rx.borrow_and_update(), Phase::Stopping);
    assert!(!lc.drain());
    lc.serving();
    assert_eq!(lc.phase(), Phase::Stopping);
    // Every earlier phase counts as reached.
    lc.reached(Phase::Draining).await;
    lc.reached(Phase::Starting(Step::LoadingModels)).await;

    // Forcing it wakes a wait for that, though it is stopping already.
    assert!(!lc.forced());
    let forced = tokio::spawn({
        let lc = lc.clone();
        async move { lc.until_forced().await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!forced.is_finished());
    lc.force();
    tokio::time::timeout(Duration::from_secs(1), forced)
        .await
        .expect("woken by the force")
        .unwrap();
    assert!(lc.forced());
    assert_eq!(lc.phase(), Phase::Stopping);

    // A forced stop from startup goes straight to stopping.
    let lc = Lifecycle::new();
    lc.force();
    assert_eq!(lc.phase(), Phase::Stopping);
    assert!(lc.forced() && !lc.ready());
}

#[tokio::test]
async fn a_drain_by_hand_is_undone_and_leaves_the_phase_alone() {
    let lc = Lifecycle::new();
    // Drained while starting: not ready once serving.
    assert!(lc.set_drained(true));
    lc.serving();
    assert_eq!(lc.phase(), Phase::Serving);
    assert!(!lc.ready() && !lc.ready_strict() && !lc.taking_work());
    assert_eq!(lc.weight(), 0);
    lc.until_not_taking_work().await;

    // Subscribers hear of each change, and only of a change.
    let mut rx = lc.subscribe();
    assert!(!lc.set_drained(true));
    assert!(!rx.has_changed().unwrap());
    let since = lc.since();
    assert!(lc.set_drained(false));
    assert!(rx.has_changed().unwrap());
    assert_eq!(*rx.borrow_and_update(), Phase::Serving);
    assert!(lc.ready() && lc.taking_work() && lc.weight() > 0);
    assert_eq!(lc.since(), since);

    // A wait for it wakes when it is drained.
    let waiting = tokio::spawn({
        let lc = lc.clone();
        async move { lc.until_not_taking_work().await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!waiting.is_finished());
    assert!(lc.set_drained(true));
    tokio::time::timeout(Duration::from_secs(1), waiting)
        .await
        .expect("woken by the drain")
        .unwrap();

    // A stop drains as usual, drained or not, and an undrain then
    // doesn't make it ready.
    assert!(lc.drain());
    assert!(lc.set_drained(false));
    assert_eq!(lc.phase(), Phase::Draining);
    assert!(!lc.ready() && !lc.taking_work());
    lc.stopping();
    assert_eq!(lc.phase(), Phase::Stopping);
}

#[test]
fn refusals_are_counted_by_listener() {
    let lc = Lifecycle::new();
    // Every listener's series is there before its first refusal.
    assert_eq!(
        lc.refused().snapshot(),
        [
            (vec!["agent"], 0),
            (vec!["health"], 0),
            (vec!["metrics"], 0)
        ]
    );
    lc.note_refused("health");
    lc.note_refused("health");
    lc.note_refused("metrics");
    assert_eq!(
        lc.refused().snapshot(),
        [
            (vec!["agent"], 0),
            (vec!["health"], 2),
            (vec!["metrics"], 1)
        ]
    );
}
