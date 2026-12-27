//! The runs of tasks taken from the line and of submitted ones, and what a
//! failing store does to them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::ErrorKind;
use apollo_domain::task::{StepState, TaskState};
use apollo_storage::Fence;

use super::fixture::{
    LONG, NODE, OTHER_NODE, finished, hold, idle, image_submission, judging, places, plant,
    plant_bulk, plant_pinned_judge, plant_revision, result_states, scheduler, screened_by,
    shared_store, stalled, submit_and_scheduler, submit_to, tiny, tiny_with_webhooks, until,
    watched_secret,
};
use crate::lifecycle::Lifecycle;
use crate::metrics::Metrics;
use crate::runner::RunEnd;
use crate::testing::config::{CLASSIFY, JUDGED};
use crate::testing::live::TinyLive;
use crate::testing::recorder::Recorder;
use crate::testing::store::Scratch;
use crate::webhook::OutboxDelivery;

#[tokio::test]
async fn a_submitted_task_runs_under_the_claim_its_submission_took() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, _folders) = tiny("");
        let store = scratch.store();
        let (submit, scheduler) = submit_and_scheduler(&store, &live);
        let submission = image_submission(&submit).await;
        let classified = submit.classify(&live, submission, None).await.unwrap();
        assert!(classified.claim.is_some(), "a stored task's claim");

        let task = finished(store.as_ref(), &classified.id).await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(
            result_states(store.as_ref(), &classified.id).await,
            BTreeMap::from([("vit".to_string(), StepState::Done)])
        );
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0, "it runs no more");
        assert_eq!(scratch.attempts(&classified.id).await, 0);
    })
    .await;
}

#[tokio::test]
async fn a_look_at_the_line_leaves_a_submission_that_is_stored_and_not_running_yet() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, _folders) = tiny("");
        let inner = scratch.store();
        let (_, scheduler) = submit_and_scheduler(&inner, &live);
        // The create lands, and its answer is late.
        let (store, gate) = stalled(Arc::clone(&inner), false);
        let submit = submit_to(&store, &live, &scheduler);
        let submission = image_submission(&submit).await;
        gate.shut_after("store_task", true);
        let classifying = tokio::spawn({
            let live = Arc::clone(&live);
            async move { submit.classify(&live, submission, None).await }
        });
        assert!(until(Duration::from_secs(30), || gate.is_shut()).await);
        let states = inner.count_tasks_by_state().await.unwrap();
        assert!(states.contains(&(TaskState::Processing, 1)), "{states:?}");
        assert!(scheduler.runs().is_empty());

        assert!(scheduler.pass().await.is_empty());
        assert!(scheduler.runs().is_empty(), "{}", scratch.name());

        gate.open();
        let classified = classifying.await.unwrap().unwrap();
        let task = finished(inner.as_ref(), &classified.id).await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(scratch.attempts(&classified.id).await, 0);
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_submitted_task_runs_when_its_caller_stopped_waiting_while_it_was_stored() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, _folders) = tiny("");
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        let (submit, scheduler) = submit_and_scheduler(&store, &live);
        let submission = image_submission(&submit).await;
        gate.hold_call("store_task");
        let calls = gate.calls();
        let classifying = tokio::spawn({
            let live = Arc::clone(&live);
            async move { submit.classify(&live, submission, None).await }
        });
        // The caller goes away while the task is being created.
        assert!(until(Duration::from_secs(10), || gate.calls() > calls + 1).await);
        classifying.abort();
        assert!(classifying.await.unwrap_err().is_cancelled());
        gate.release_call();

        let deadline = Instant::now() + Duration::from_secs(30);
        let completed = loop {
            let states = inner.count_tasks_by_state().await.unwrap();
            if states.contains(&(TaskState::Completed, 1)) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(
            completed,
            "the task runs to its finish ({})",
            scratch.name()
        );
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0, "it runs no more");
    })
    .await;
}

#[tokio::test]
async fn a_run_whose_store_failed_for_a_moment_is_tried_again_under_its_claim_and_finishes() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let inner = scratch.store();
    let (store, gate) = stalled(Arc::clone(&inner), false);
    plant(inner.as_ref(), &live, &folders, "flaky", None, None).await;
    let scheduler = scheduler(store, &live, &folders, NODE, LONG);
    // The run's first write fails, as when the database is busy.
    gate.fail_call("write_batch", 0, 1);
    assert_eq!(scheduler.pass().await, ["flaky"]);

    let task = finished(inner.as_ref(), "flaky").await;
    assert_eq!(task.state, TaskState::Completed);
    assert_eq!(
        result_states(inner.as_ref(), "flaky").await,
        BTreeMap::from([("vit".to_string(), StepState::Done)])
    );
    idle(&scheduler).await;
    assert!(
        scheduler.claims().waiting_to_give_back().is_empty(),
        "the claim was kept"
    );
    assert_eq!(scheduler.admission().in_flight(), 0);
    assert_eq!(scratch.attempts("flaky").await, 0);
}

#[tokio::test]
async fn a_run_whose_store_fails_three_times_gives_its_task_back_and_it_finishes() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let inner = scratch.store();
        let (failing, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "unlucky", None, None).await;
        let a = scheduler(failing, &live, &folders, NODE, LONG);
        let b = scheduler(Arc::clone(&inner), &live, &folders, OTHER_NODE, LONG);
        gate.fail_call("write_batch", 0, 3);
        assert_eq!(a.pass().await, ["unlucky"]);
        idle(&a).await;

        assert!(a.claims().waiting_to_give_back().is_empty());
        let waiting = inner.get_task("unlucky").await.unwrap().unwrap();
        assert_eq!(waiting.state, TaskState::Queued, "{}", scratch.name());
        assert_eq!(scratch.lease("unlucky").await.0, None);
        assert!(inner.pending_events().await.unwrap().is_empty());
        // Another main takes it at once.
        assert_eq!(b.pass().await, ["unlucky"]);
        let task = finished(inner.as_ref(), "unlucky").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(scratch.attempts("unlucky").await, 0, "no crash");
        idle(&b).await;
    })
    .await;
}

#[tokio::test]
async fn a_task_that_cant_be_given_back_either_is_given_back_at_the_next_renewal() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (failing, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "unlucky", None, None).await;
        let scheduler = scheduler(failing, &live, &folders, NODE, LONG);
        gate.fail_call("write_batch", 0, 3);
        gate.hold_call("write_batch");
        assert_eq!(scheduler.pass().await, ["unlucky"]);
        gate.fail_call("free", 0, 1);
        gate.release_call();
        idle(&scheduler).await;

        let held = inner.get_task("unlucky").await.unwrap().unwrap();
        assert_eq!(held.state, TaskState::Processing, "{}", scratch.name());
        let waiting = scheduler.claims().waiting_to_give_back();
        assert_eq!(waiting.len(), 1, "{}", scratch.name());
        scheduler.claims().give_back().await;
        assert!(scheduler.claims().waiting_to_give_back().is_empty());
        assert_eq!(hold(inner.as_ref(), "unlucky", "next").await, Some(0));
    })
    .await;
}

#[tokio::test]
async fn a_task_given_back_for_an_error_waits_out_a_pause_while_the_work_behind_it_runs() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let inner = scratch.store();
        let (failing, gate) = stalled(Arc::clone(&inner), true);
        plant(inner.as_ref(), &live, &folders, "unlucky", None, None).await;
        let pause = Duration::from_secs(2);
        let scheduler = scheduler(failing, &live, &folders, NODE, LONG)
            .with_max_concurrent(1, 1)
            .with_pause(pause);
        let takes = || gate.lines().iter().filter(|line| *line == "take").count();
        gate.fail_call("write_batch", 0, 3);
        assert_eq!(scheduler.pass().await, ["unlucky"]);
        idle(&scheduler).await;
        let given_back = Instant::now();

        plant(inner.as_ref(), &live, &folders, "healthy", None, None).await;
        assert_eq!(scheduler.pass().await, ["healthy"], "{}", scratch.name());
        idle(&scheduler).await;
        let mut looks = 0;
        while given_back.elapsed() < pause / 2 {
            assert!(scheduler.pass().await.is_empty(), "{}", scratch.name());
            looks += 1;
        }
        assert!(looks > 1);
        assert_eq!(takes(), 2, "{}", scratch.name());

        tokio::time::sleep(pause.saturating_sub(given_back.elapsed())).await;
        assert_eq!(scheduler.pass().await, ["unlucky"], "{}", scratch.name());
        let task = finished(inner.as_ref(), "unlucky").await;
        assert_eq!(task.state, TaskState::Completed);
        assert_eq!(takes(), 3);
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn a_task_whose_model_a_reload_took_goes_back_into_the_line_for_a_main_that_has_it() {
    for after_a_try in [false, true] {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let case = format!("{}, after a try: {after_a_try}", scratch.name());
            let tiny = TinyLive::new(CLASSIFY);
            let without = tiny.rebuilt(|config| {
                config.plans.clear();
                config.models.get_mut("vit").unwrap().enabled = false;
            });
            let (live, folders) = tiny.into_shared();
            let inner = scratch.store();
            let (store, gate) = stalled(Arc::clone(&inner), true);
            plant(inner.as_ref(), &live, &folders, "t", None, None).await;
            let a = scheduler(store, &live, &folders, NODE, LONG);
            let b = scheduler(Arc::clone(&inner), &live, &folders, OTHER_NODE, LONG);
            let taking = tokio::spawn({
                if after_a_try {
                    gate.hold_call("write_batch");
                    gate.fail_call("write_batch", 0, 1);
                } else {
                    gate.shut_after("take", true);
                }
                let a = a.clone();
                async move { a.pass().await }
            });
            let writes = || {
                let lines = gate.lines();
                lines.iter().any(|line| line.starts_with("write_batch"))
            };
            let there = || gate.is_shut() || writes();
            assert!(until(Duration::from_secs(10), there).await, "{case}");
            a.set_live(Arc::new(without.unwrap())).await;
            gate.open();
            gate.release_call();
            assert_eq!(taking.await.unwrap(), ["t"], "{case}");
            idle(&a).await;

            let waiting = inner.get_task("t").await.unwrap().unwrap();
            assert_eq!(waiting.state, TaskState::Queued, "{case}: {waiting:?}");
            assert_eq!(scratch.lease("t").await.0, None, "{case}");
            assert_eq!(a.admission().in_flight(), 0, "{case}");
            assert!(a.pass().await.is_empty(), "{case}: not taken again");
            assert_eq!(b.pass().await, ["t"], "{case}");
            let task = finished(inner.as_ref(), "t").await;
            assert_eq!(task.state, TaskState::Completed, "{case}");
            assert_eq!(scratch.attempts("t").await, 0, "{case}: no crash");
            idle(&b).await;
        })
        .await;
    }
}

#[tokio::test]
async fn a_run_that_lost_its_claim_leaves_the_count_of_the_next_run_of_its_task() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("");
    let store = scratch.store();
    let task = plant(store.as_ref(), &live, &folders, "again", None, None).await;
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
    let earlier = scheduler.begun("again", "earlier");
    let next = scheduler.begun("again", "next");
    assert!(earlier.held.lease.lost());

    let fence = Fence::Claim("earlier");
    let run = scheduler.task_run(Arc::clone(&live), &task, fence, &earlier.held.lease.cancel);
    let end = scheduler.store_end(&run, RunEnd::Lost).await.unwrap();
    assert_eq!(end, None);
    assert_eq!(scheduler.admission().in_flight(), 1, "at its finish");
    drop(earlier);
    assert_eq!(scheduler.admission().in_flight(), 1, "as it drops");
    drop(next);
    assert_eq!(scheduler.admission().in_flight(), 0);
}

#[tokio::test]
async fn a_taken_task_runs_its_stored_revision_under_its_claim() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        plant(store.as_ref(), &live, &folders, "open", None, None).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

        assert_eq!(scheduler.pass().await, ["open"]);
        let task = finished(store.as_ref(), "open").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert_eq!(
            result_states(store.as_ref(), "open").await,
            BTreeMap::from([("vit".to_string(), StepState::Done)])
        );
        assert_eq!(
            scratch.lease("open").await.0.as_deref(),
            Some("main:node-a/process-1")
        );
        assert_eq!(scratch.attempts("open").await, 0, "it never crashed");
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
        // Nothing is left to take.
        assert!(scheduler.pass().await.is_empty());
    })
    .await;
}

#[tokio::test]
async fn this_node_delivers_the_finished_event_its_finish_claimed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let store = scratch.store();
        plant(store.as_ref(), &live, &folders, "hooked", None, None).await;
        let sink = Arc::new(Recorder::default());
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let outbox = OutboxDelivery::new(
            Arc::clone(&store),
            sink.clone(),
            scheduler.holder(),
            LONG,
            Lifecycle::new(),
            scheduler.contact(),
            Arc::new(Metrics::new()),
        );
        let scheduler = scheduler.with_outbox(outbox);

        assert_eq!(scheduler.pass().await, ["hooked"]);
        let task = finished(store.as_ref(), "hooked").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        assert!(
            until(Duration::from_secs(10), || !sink
                .finished("hooked")
                .is_empty())
            .await,
            "the event was never sent"
        );
        assert_eq!(sink.finished("hooked"), [TaskState::Completed]);
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn without_an_outbox_here_the_finished_event_is_left_to_any_instance() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny_with_webhooks();
        let store = scratch.store();
        plant(store.as_ref(), &live, &folders, "pending", None, None).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

        assert_eq!(scheduler.pass().await, ["pending"]);
        let task = finished(store.as_ref(), "pending").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        let pending = store.pending_events().await.unwrap();
        assert!(
            pending.iter().any(|event| event.task_id == "pending"),
            "{pending:?}"
        );
        assert_eq!(
            scratch.outbox_claim("pending").await.0,
            None,
            "claimed by nobody"
        );
        idle(&scheduler).await;
    })
    .await;
}

#[tokio::test]
async fn a_task_whose_revision_is_not_stored_is_failed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        plant_revision(store.as_ref(), &folders, "lost", "missing", None, None).await;
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

        assert_eq!(scheduler.pass().await, ["lost"]);
        let task = finished(store.as_ref(), "lost").await;
        assert_eq!(task.state, TaskState::Failed, "{}", scratch.name());
        let error = task.error.expect("the task's error");
        assert_eq!(error.kind, ErrorKind::Internal);
        assert!(error.message.contains("`missing`"), "{}", error.message);
        idle(&scheduler).await;
        assert_eq!(scheduler.admission().in_flight(), 0);
    })
    .await;
}

#[tokio::test]
async fn a_waiting_task_whose_cancel_was_requested_ends_cancelled_without_running() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        // Its plan can't even be read: a run would fail it.
        plant_revision(store.as_ref(), &folders, "unwanted", "missing", None, None).await;
        assert!(store.request_cancel("unwanted").await.unwrap().is_stored());
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);

        assert!(scheduler.pass().await.is_empty(), "{}", scratch.name());
        scheduler.clean_up_once().await;
        let task = finished(store.as_ref(), "unwanted").await;
        assert_eq!(task.state, TaskState::Cancelled, "{}", scratch.name());
        assert!(result_states(store.as_ref(), "unwanted").await.is_empty());
        assert!(scheduler.runs().is_empty());
    })
    .await;
}

#[tokio::test]
async fn two_schedulers_on_one_database_never_both_run_a_task() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        let ids: BTreeSet<String> = (0..8).map(|n| format!("task-{n}")).collect();
        for id in &ids {
            plant(store.as_ref(), &live, &folders, id, None, None).await;
        }
        let a = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let b = scheduler(Arc::clone(&store), &live, &folders, OTHER_NODE, LONG);

        let (by_a, by_b) = tokio::join!(a.pass(), b.pass());
        let a_set: BTreeSet<String> = by_a.iter().cloned().collect();
        let b_set: BTreeSet<String> = by_b.iter().cloned().collect();
        assert!(
            a_set.is_disjoint(&b_set),
            "both ran {:?}",
            a_set.intersection(&b_set)
        );
        assert_eq!(by_a.len() + by_b.len(), ids.len(), "{}", scratch.name());
        assert_eq!(&a_set | &b_set, ids);

        for id in &ids {
            let task = finished(store.as_ref(), id).await;
            assert_eq!(task.state, TaskState::Completed, "{id}");
            assert_eq!(scratch.attempts(id).await, 0, "{id}");
            let (holder, _) = scratch.lease(id).await;
            let expected = if a_set.contains(id) {
                "main:node-a/process-1"
            } else {
                "main:node-b/process-1"
            };
            assert_eq!(holder.as_deref(), Some(expected), "{id}");
        }
        idle(&a).await;
        idle(&b).await;
        assert!(a.pass().await.is_empty());
        assert!(b.pass().await.is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_pinned_task_is_taken_only_by_its_node() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let (store, _gate) = shared_store(scratch);
        plant(
            store.as_ref(),
            &live,
            &folders,
            "pinned",
            None,
            Some(OTHER_NODE),
        )
        .await;
        let a = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        let b = scheduler(Arc::clone(&store), &live, &folders, OTHER_NODE, LONG);

        assert!(a.pass().await.is_empty(), "{}", scratch.name());
        assert_eq!(b.pass().await, ["pinned"]);
        let task = finished(store.as_ref(), "pinned").await;
        assert_eq!(task.state, TaskState::Completed);
        idle(&b).await;
    })
    .await;
}

#[tokio::test]
async fn full_limits_for_new_work_keep_no_waiting_task_from_running() {
    let scratch = Scratch::sqlite().await;
    let (live, folders) = tiny("[app]\nmax_pending = 1\nmax_pending_bulk = 1");
    let store = scratch.store();
    for id in ["first", "second"] {
        plant(store.as_ref(), &live, &folders, id, None, None).await;
    }
    for id in ["third", "fourth"] {
        plant_bulk(store.as_ref(), &live, &folders, id, None).await;
    }
    let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
    let mut started = scheduler.pass().await;
    started.sort();
    assert_eq!(started, ["first", "fourth", "second", "third"]);
    for id in &started {
        let task = finished(store.as_ref(), id).await;
        assert_eq!(task.state, TaskState::Completed);
    }
    idle(&scheduler).await;
}

#[tokio::test]
async fn a_judge_task_counts_as_queued_until_it_is_evaluated_and_running_until_it_finished() {
    let (live, folders) = TinyLive::new(JUDGED).into_shared();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let inner = scratch.store();
        let (store, gate) = stalled(Arc::clone(&inner), false);
        let secret = watched_secret(Arc::clone(&inner), "1").await;
        let scheduler = judging(scheduler(store, &live, &folders, NODE, LONG), secret);
        let policy = screened_by(&live, &["bert"]);
        plant_pinned_judge(inner.as_ref(), "judged", &policy, None).await;
        let counts = || {
            let places = places(&scheduler);
            (places.queued(), places.running)
        };

        // Screened, and about to read what it is judged over.
        gate.hold_call("task_refs");
        gate.hold_also("finish_task");
        assert_eq!(scheduler.pass().await, ["judged"]);
        while result_states(inner.as_ref(), "judged").await.get("bert") != Some(&StepState::Done) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(counts(), (1, 0), "{}", scratch.name());

        gate.release_only("task_refs");
        assert!(until(LONG, || counts() == (0, 1)).await, "{:?}", counts());

        gate.release_call();
        let task = finished(inner.as_ref(), "judged").await;
        assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
        idle(&scheduler).await;
        assert_eq!(counts(), (0, 0), "{}", scratch.name());
    })
    .await;
}
