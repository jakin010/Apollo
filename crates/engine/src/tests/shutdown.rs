use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::{ItemState, TaskState};

use crate::testing::{Fixture, NSFW, config_in, crashed_claim, task, wait_within};
use crate::{Engine, Submission};

#[tokio::test]
async fn shutdown_hands_back_only_its_own_claims() {
    let f = Fixture::new().await;
    f.storage
        .create_task(
            &task("t", TaskState::Processing, ItemState::Processing, None),
            Some(&crashed_claim()),
            None,
        )
        .await
        .unwrap();
    // And one this engine runs.
    let mine = apollo_storage::Lease {
        token: "mine",
        node: f.engine.node(),
        ..crashed_claim()
    };
    f.storage
        .create_task(
            &task("m", TaskState::Processing, ItemState::Processing, None),
            Some(&mine),
            None,
        )
        .await
        .unwrap();
    let _run = f
        .engine
        .register("m", "mine".into(), Instant::now())
        .unwrap();

    f.engine.shutdown().await;

    // Its own was handed back: taking it counts no attempt.
    let later = apollo_storage::Lease {
        token: "later",
        ..crashed_claim()
    };
    assert_eq!(
        f.storage
            .claim_task(
                "m",
                &later,
                apollo_storage::ClaimMode::Force,
                Duration::ZERO
            )
            .await
            .unwrap(),
        Some(0)
    );

    // Not this engine's claim: still a crash's, so taking it over counts one.
    let next = apollo_storage::Lease {
        token: "next",
        ..crashed_claim()
    };
    let attempts = f
        .storage
        .claim_task("t", &next, apollo_storage::ClaimMode::Force, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(attempts, Some(1));
}

#[tokio::test]
async fn shutdown_hands_back_claims_of_stopped_runs() {
    let f = Fixture::new().await;
    let mine = apollo_storage::Lease {
        token: "stopped",
        node: f.engine.node(),
        ..crashed_claim()
    };
    f.storage
        .create_task(
            &task("s", TaskState::Processing, ItemState::Processing, None),
            Some(&mine),
            None,
        )
        .await
        .unwrap();
    // A run stopped for want of a renewal, which has ended, its claim not
    // handed back yet.
    f.engine
        .inner
        .unreleased
        .lock()
        .unwrap()
        .push(apollo_storage::Held {
            task_id: "s".into(),
            token: "stopped".into(),
        });

    f.engine.shutdown().await;

    let later = apollo_storage::Lease {
        token: "later",
        ..crashed_claim()
    };
    assert_eq!(
        f.storage
            .claim_task(
                "s",
                &later,
                apollo_storage::ClaimMode::Force,
                Duration::ZERO
            )
            .await
            .unwrap(),
        Some(0),
        "handed back at shutdown: taking it counts no attempt"
    );
}

#[tokio::test]
async fn hand_back_on_a_stalled_store_gives_up_after_the_limit() {
    let (f, gate) = Fixture::stalled(true).await;
    let (engine, sqlite) = (f.engine, f.storage);
    let mine = apollo_storage::Lease {
        token: "mine",
        node: engine.node(),
        ..crashed_claim()
    };
    sqlite
        .create_task(
            &task("m", TaskState::Processing, ItemState::Processing, None),
            Some(&mine),
            None,
        )
        .await
        .unwrap();
    let _run = engine.register("m", "mine".into(), Instant::now()).unwrap();

    // The database stops answering as the instance stops.
    gate.shut();
    let started = Instant::now();
    assert!(!engine.shutdown_within(Duration::from_millis(300)).await);
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(300) && took < Duration::from_secs(1),
        "gave up after {took:?}"
    );

    // Not handed back: taking it over counts an attempt.
    gate.open();
    let later = apollo_storage::Lease {
        token: "later",
        ..crashed_claim()
    };
    assert_eq!(
        sqlite
            .claim_task(
                "m",
                &later,
                apollo_storage::ClaimMode::Force,
                Duration::ZERO
            )
            .await
            .unwrap(),
        Some(1)
    );
}

#[tokio::test]
async fn a_stop_during_recovery_hands_back_the_claim_it_was_making() {
    // The stop comes while the claim's answer is late (it landed), then
    // while the read after the claim waits.
    for hold_answer in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let config = config_in(&dir, &format!("[app]\nmax_concurrent = 1\n{NSFW}"));
        let sqlite = apollo_storage::open(&config.database).await.unwrap();
        // A task a crash left, which the start takes over.
        let mut crashed = task("t", TaskState::Processing, ItemState::Processing, None);
        crashed.items[0].models = vec!["nsfw".into()];
        crashed.items[0].input = Submission::local_file().input;
        sqlite
            .create_task(&crashed, Some(&crashed_claim()), None)
            .await
            .unwrap();
        let (stalled, gate) = crate::testing::Stalled::new(sqlite.clone());
        let lc = crate::Lifecycle::new();
        lc.starting(crate::Step::RecoveringTasks);
        let engine = Engine::with_lifecycle(
            Arc::new(config),
            Arc::new(stalled),
            None,
            "n".into(),
            lc.clone(),
        )
        .unwrap();
        // Its item waits for the only slot, so the task is unfinished at the
        // hand-back.
        let _slot = engine.inner.gate.clone().acquire(0).await;

        // Recovery as the start runs it: dropped once a stop is asked for.
        gate.shut_after("claim_task", hold_answer);
        let start = tokio::spawn({
            let (engine, lc) = (engine.clone(), lc.clone());
            async move {
                tokio::select! {
                    biased;
                    () = lc.reached(crate::Phase::Draining) => None,
                    resumed = engine.recover() => Some(resumed),
                }
            }
        });
        assert!(
            wait_within(Duration::from_secs(5), || gate.is_shut()).await,
            "never claimed"
        );
        assert!(lc.drain());
        assert!(start.await.unwrap().is_none(), "the stop ends the start");

        // The hand-back covers the claim recovery was making.
        lc.stopping();
        gate.open();
        assert!(engine.hand_back().await);
        let next = apollo_storage::Lease {
            token: "next",
            ..crashed_claim()
        };
        assert_eq!(
            sqlite
                .claim_task("t", &next, apollo_storage::ClaimMode::Force, Duration::ZERO)
                .await
                .unwrap(),
            Some(1),
            "only the crash counts an attempt (answer held: {hold_answer})"
        );
    }
}
