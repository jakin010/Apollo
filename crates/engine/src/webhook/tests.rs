//! FINISHED events delivered from the outbox under delivery claims, and
//! PROGRESS events pushed best-effort.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_domain::TaskState;
use apollo_domain::judgement::{Coverage, Judgement};
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::slot::Unit;
use apollo_domain::task::{Input, RunProfile, StepResult, StepState, Task, TaskKind, WorkClass};
use apollo_storage::dto::{Finish, NewJudge, OwnerScope, PendingEvent, TaskInput, Update};
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Delivery, Fence, Finished, Lease};
use tokio::sync::broadcast;
use tracing::Level;

use super::{OutboxDelivery, ProgressPush};
use crate::dto::EventKind;
use crate::lifecycle::Lifecycle;
use crate::metrics::Metrics;
use crate::scheduler::Contact;
use crate::testing::config::ORDERED;
use crate::testing::live::TinyLive;
use crate::testing::recorder::{RECORDER_TARGET, Recorder};
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;
use crate::testing::{Logs, subject_of};
use crate::watch::progress_watch::{ProgressWatch, WatchBump};

const TOKEN: &str = "claim-1";
const REVISION: &str = "rev-1";

/// The claim of the instances' deliveries: short, so a lapse comes soon.
const TTL: Duration = Duration::from_secs(3);

/// A task `id` over a text, claimed as [`TOKEN`].
async fn planted(store: &dyn Storage, id: &str) -> Task {
    store.put_revision(REVISION, b"{}").await.unwrap();
    let task = Task::new(id, TaskKind::Classify, REVISION, RunProfile::Normal, None);
    let lease = Lease::new(TOKEN, "node-a", "p1", Duration::from_secs(60));
    store
        .create_plain(&task, Input::Text("some text".into()), Some(&lease))
        .await;
    task
}

/// Finishes `id` Completed, writing its FINISHED event as `delivery` says.
async fn finish(store: &dyn Storage, id: &str, delivery: Delivery<'_>) {
    let written = store
        .finish_plain(
            id,
            TaskState::Completed,
            Some(0),
            Fence::Claim(TOKEN),
            delivery,
        )
        .await;
    assert_eq!(written, Finished::Written);
}

fn strings(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    let owned = entries.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    owned.collect()
}

/// What the client sent with [`planted_judge`] to get back in its webhook.
fn passthrough() -> BTreeMap<String, String> {
    strings(&[("k3y", "valu3"), ("other", "")])
}

/// The metadata of [`planted_judge`].
fn metadata() -> BTreeMap<String, String> {
    strings(&[("ref", "42")])
}

/// A judge task `id`, claimed as [`TOKEN`].
async fn planted_judge(store: &dyn Storage, id: &str) {
    let task = Task {
        judge: Some("profiles".parse().unwrap()),
        class: WorkClass::Bulk,
        metadata: metadata(),
        ..Task::new(id, TaskKind::Judge, REVISION, RunProfile::Normal, None)
    };
    let input = TaskInput {
        passthrough: passthrough(),
        ..TaskInput::new(subject_of(&[]))
    };
    let secret = SubjectSecret::for_try();
    let new = NewJudge {
        subject_key_hash: secret.subject_key_hash("user-1"),
        secret_id: secret.id().clone(),
        deadline: Duration::from_secs(3600),
        refs: Vec::new(),
    };
    let lease = Lease::new(TOKEN, "node-a", "p1", Duration::from_secs(60));
    store
        .create_task(&task, &input, Some(&new), Some(&lease), None)
        .await
        .unwrap();
    store.hold_plain(id, Fence::Claim(TOKEN)).await;
}

/// Finishes the judge `id` as `state`, completed with a judgement, its
/// FINISHED event claimed by `a`.
async fn finish_judge(store: &dyn Storage, id: &str, state: TaskState) {
    let judgement = (state == TaskState::Completed).then(|| Judgement {
        sets: Vec::new(),
        review: Vec::new(),
        tier: None,
        low_coverage: false,
        coverage: Coverage::default(),
        policy_revision: REVISION.into(),
        model_revision: None,
        judge_revision: None,
        secret_id: SubjectSecret::for_try().id().clone(),
    });
    let finish = Finish {
        judgement,
        ..Finish::new(state)
    };
    let written = store
        .finish_task(id, Fence::Claim(TOKEN), claimed_by("a", TTL), &finish)
        .await
        .unwrap();
    assert_eq!(written, Finished::Written);
}

/// The FINISHED event of `id`, claimed by `holder` for `ttl`.
fn claimed_by(holder: &str, ttl: Duration) -> Delivery<'_> {
    Delivery::Claim {
        holder,
        target: RECORDER_TARGET,
        ttl,
    }
}

fn event(id: &str) -> PendingEvent {
    event_of(id, TaskState::Completed)
}

fn event_of(id: &str, state: TaskState) -> PendingEvent {
    PendingEvent {
        task_id: id.to_string(),
        state,
    }
}

/// A delivery as `holder` through `sink`, with no waits between attempts.
fn delivery(store: &Arc<dyn Storage>, sink: &Arc<Recorder>, holder: &str) -> OutboxDelivery {
    delivery_with(
        store,
        sink,
        holder,
        Lifecycle::new(),
        vec![Duration::ZERO; 3],
    )
}

fn delivery_with(
    store: &Arc<dyn Storage>, sink: &Arc<Recorder>, holder: &str, lifecycle: Lifecycle,
    backoff: Vec<Duration>,
) -> OutboxDelivery {
    delivery_in_touch(store, sink, holder, lifecycle, backoff, Arc::default())
}

/// [`delivery_with`], its database calls noted in `contact`.
fn delivery_in_touch(
    store: &Arc<dyn Storage>, sink: &Arc<Recorder>, holder: &str, lifecycle: Lifecycle,
    backoff: Vec<Duration>, contact: Arc<Contact>,
) -> OutboxDelivery {
    OutboxDelivery::new(
        store.clone(),
        sink.clone(),
        holder,
        TTL,
        lifecycle,
        contact,
        Arc::new(Metrics::new()),
    )
    .with_backoff(backoff)
}

async fn pending(store: &dyn Storage) -> Vec<String> {
    let events = store.pending_events().await.unwrap();
    events.into_iter().map(|event| event.task_id).collect()
}

/// Runs a round and waits for every send it started.
async fn round(delivery: &OutboxDelivery) -> usize {
    let round = delivery.round().await;
    let started = round.sends.len();
    for send in round.sends {
        send.await.unwrap();
    }
    started
}

/// Waits up to 10 s for `done` to hold.
async fn within(what: &str, done: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_event_this_instance_finished_is_sent_once_and_marked_delivered() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted(&*store, "t1").await;
        finish(&*store, "t1", claimed_by("a", TTL)).await;
        let sink = Arc::new(Recorder::default());
        let a = OutboxDelivery::new(
            store.clone(),
            sink.clone(),
            "a",
            TTL,
            Lifecycle::new(),
            Arc::default(),
            Arc::new(Metrics::new()),
        );

        a.deliver(event("t1")).unwrap().await.unwrap();

        let events = sink.events();
        assert_eq!(events.len(), 1, "{}", scratch.name());
        assert_eq!(events[0].kind, EventKind::Finished);
        assert_eq!(events[0].task.id, "t1");
        assert_eq!(events[0].task.state, TaskState::Completed);
        assert_eq!(events[0].attempt, 1);
        assert_eq!(events[0].passthrough, BTreeMap::new());
        assert!(pending(&*store).await.is_empty(), "{}", scratch.name());
        assert_eq!(round(&a).await, 0, "a delivered event is not taken again");
        assert_eq!(sink.finished("t1"), [TaskState::Completed]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_round_claims_and_sends_the_events_nobody_holds() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        for id in ["t1", "t2"] {
            planted(&*store, id).await;
            finish(&*store, id, Delivery::Open { target: None }).await;
        }
        let sink = Arc::new(Recorder::default());
        let a = delivery(&store, &sink, "a");

        assert_eq!(round(&a).await, 2, "{}", scratch.name());

        assert_eq!(sink.finished("t1"), [TaskState::Completed]);
        assert_eq!(sink.finished("t2"), [TaskState::Completed]);
        assert!(pending(&*store).await.is_empty());
        assert_eq!(round(&a).await, 0);
        assert_eq!(sink.events().len(), 2);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_send_is_handed_back_and_sent_by_the_next_round() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted(&*store, "t1").await;
        finish(&*store, "t1", claimed_by("a", TTL)).await;
        let sink = Arc::new(Recorder::failing(3));
        let a = delivery(&store, &sink, "a");

        a.deliver(event("t1")).unwrap().await.unwrap();

        assert_eq!(sink.attempts(), 3, "every attempt of the delivery was made");
        assert!(sink.events().is_empty());
        assert_eq!(pending(&*store).await, ["t1"], "{}", scratch.name());
        assert_eq!(
            scratch.outbox_claim("t1").await.0,
            None,
            "the claim was handed back"
        );

        assert_eq!(round(&a).await, 1, "{}", scratch.name());

        let events = sink.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].task.state, TaskState::Completed);
        assert_eq!(events[0].attempt, 1, "the attempts are counted again");
        assert!(pending(&*store).await.is_empty());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delivery_whose_claim_lapsed_is_sent_by_the_next_claimant() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted(&*store, "t1").await;
        // A sender that crashed before it sent the event.
        finish(
            &*store,
            "t1",
            claimed_by("crashed", Duration::from_secs(60)),
        )
        .await;
        let sink = Arc::new(Recorder::default());
        let b = delivery(&store, &sink, "b");

        if !store.several_mains() {
            // A database only this process uses: nobody else can hold it.
            assert_eq!(round(&b).await, 1);
            assert_eq!(sink.finished("t1"), [TaskState::Completed]);
            assert!(pending(&*store).await.is_empty());
            return;
        }
        assert_eq!(round(&b).await, 0, "a live claim of another holder stays");
        scratch
            .expire_outbox_claim("t1", Duration::from_secs(1))
            .await;
        assert_eq!(
            round(&b).await,
            0,
            "an instance takes lapsed claims only once settled"
        );
        tokio::time::sleep(TTL).await;

        assert_eq!(round(&b).await, 1);

        assert_eq!(sink.finished("t1"), [TaskState::Completed]);
        assert!(pending(&*store).await.is_empty());
        assert_eq!(round(&b).await, 0);
        assert_eq!(sink.events().len(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_delivery_renews_its_claim_and_is_sent_once() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        // Another instance, on a shared database only: SQLite has one.
        let quick = Arc::new(Recorder::default());
        let b = delivery(&store, &quick, "b");
        if store.several_mains() {
            // `b` starts its contact with the database, so it is settled
            // by the time `a`'s first claim would have lapsed.
            assert_eq!(round(&b).await, 0);
        }
        planted(&*store, "t1").await;
        finish(&*store, "t1", claimed_by("a", TTL)).await;
        let slow = Arc::new(Recorder::slow(TTL + Duration::from_secs(2)));
        let a = delivery(&store, &slow, "a");
        let renewals = a.spawn(Duration::from_secs(3600));

        let sending = a.deliver(event("t1")).unwrap();
        tokio::time::sleep(TTL + Duration::from_millis(500)).await;

        assert_eq!(
            scratch.outbox_claim("t1").await,
            (Some("a".to_string()), true),
            "the claim outlived its first ttl ({})",
            scratch.name()
        );
        assert_eq!(round(&a).await, 0, "a round leaves it to its delivery");
        if store.several_mains() {
            assert_eq!(round(&b).await, 0, "a renewed claim is not taken over");
        }
        sending.await.unwrap();
        renewals.abort();

        assert_eq!(slow.attempts(), 1);
        assert_eq!(slow.finished("t1"), [TaskState::Completed]);
        assert!(quick.events().is_empty());
        assert!(pending(&*store).await.is_empty());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delivery_taken_over_stops_before_its_next_attempt() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        if !store.several_mains() {
            return;
        }
        let quick = Arc::new(Recorder::default());
        let b = delivery(&store, &quick, "b");
        assert_eq!(round(&b).await, 0);
        tokio::time::sleep(TTL).await;
        planted(&*store, "t1").await;
        finish(&*store, "t1", claimed_by("a", TTL)).await;
        let refusing = Arc::new(Recorder::failing(10));
        let backoff = vec![Duration::ZERO, Duration::from_secs(3)];
        let a = delivery_with(&store, &refusing, "a", Lifecycle::new(), backoff);

        let sending = a.deliver(event("t1")).unwrap();
        within("the first attempt", || refusing.attempts() == 1).await;
        // `a` stopped renewing (it lost contact), and `b` took over.
        scratch
            .expire_outbox_claim("t1", Duration::from_secs(1))
            .await;
        assert_eq!(round(&b).await, 1);
        a.renew().await;
        sending.await.unwrap();

        assert_eq!(refusing.attempts(), 1, "no attempt after the takeover");
        assert_eq!(quick.finished("t1"), [TaskState::Completed]);
        assert!(pending(&*store).await.is_empty());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outage_between_two_rounds_keeps_an_idle_delivery_from_lapsed_claims_for_a_lease() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        if !store.several_mains() {
            return;
        }
        let contact = Arc::new(Contact::default());
        let sink = Arc::new(Recorder::default());
        let b = delivery_in_touch(
            &store,
            &sink,
            "b",
            Lifecycle::new(),
            vec![Duration::ZERO],
            Arc::clone(&contact),
        );
        assert_eq!(round(&b).await, 0);
        tokio::time::sleep(TTL).await;
        // A claim that lapsed while the database was out of reach, its
        // holder still sending.
        planted(&*store, "t1").await;
        finish(&*store, "t1", claimed_by("a", TTL)).await;
        scratch
            .expire_outbox_claim("t1", Duration::from_secs(1))
            .await;
        // The outage, between two rounds of `b`, which had nothing in
        // flight: only the scheduler's renewals and passes saw it.
        contact.connected(false);
        contact.connected(true);

        assert_eq!(
            round(&b).await,
            0,
            "a lapsed claim waits a lease after the database came back"
        );
        assert!(sink.events().is_empty());
        tokio::time::sleep(TTL).await;
        assert_eq!(round(&b).await, 1);
        assert_eq!(sink.finished("t1"), [TaskState::Completed]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_zero_interval_runs_no_rounds_but_still_renews_the_deliveries() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted(&*store, "open").await;
        finish(&*store, "open", Delivery::Open { target: None }).await;
        planted(&*store, "sending").await;
        finish(&*store, "sending", claimed_by("a", TTL)).await;
        let sink = Arc::new(Recorder::slow(TTL + Duration::from_secs(1)));
        let a = delivery(&store, &sink, "a");

        let loops = a.spawn(Duration::ZERO);
        let sending = a.deliver(event("sending")).unwrap();
        tokio::time::sleep(TTL + Duration::from_millis(500)).await;

        assert_eq!(
            scratch.outbox_claim("open").await.0,
            None,
            "no round claimed the open event ({})",
            scratch.name()
        );
        assert_eq!(
            scratch.outbox_claim("sending").await,
            (Some("a".to_string()), true),
            "the delivery's claim outlived its first ttl ({})",
            scratch.name()
        );
        sending.await.unwrap();
        loops.abort();
        assert_eq!(sink.attempts(), 1, "{}", scratch.name());
        assert_eq!(pending(&*store).await, ["open"]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_round_that_claimed_an_event_delivered_meanwhile_does_not_send_it_again() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    planted(&*store, "t1").await;
    finish(&*store, "t1", claimed_by("a", TTL)).await;
    let sink = Arc::new(Recorder::slow(Duration::from_millis(300)));
    let a = delivery(&store, &sink, "a");
    // The same instance's rounds, whose claim answers late: as a round whose
    // future resumes only after the immediate delivery has finished.
    let (stalled, gate) = Stalled::new(Arc::clone(&store));
    let stalled: Arc<dyn Storage> = Arc::new(stalled);
    let rounds = delivery(&stalled, &sink, "a");

    let sending = a.deliver(event("t1")).unwrap();
    within("the immediate send", || sink.attempts() == 1).await;
    gate.shut_after("claim_pending_events", true);
    let late_round = tokio::spawn(async move { round(&rounds).await });
    within("the round's claim", || gate.is_shut()).await;
    sending.await.unwrap();
    assert!(pending(&*store).await.is_empty());
    gate.open();
    late_round.await.unwrap();

    assert_eq!(sink.attempts(), 1, "the round sent nothing");
    assert_eq!(sink.finished("t1"), [TaskState::Completed]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_instance_that_takes_no_more_work_claims_no_event() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted(&*store, "t1").await;
        finish(&*store, "t1", Delivery::Open { target: None }).await;
        let sink = Arc::new(Recorder::default());
        let lifecycle = Lifecycle::new();
        let a = delivery_with(&store, &sink, "a", lifecycle.clone(), vec![Duration::ZERO]);
        assert!(lifecycle.drain());

        assert_eq!(round(&a).await, 0, "{}", scratch.name());

        assert!(sink.events().is_empty());
        assert_eq!(pending(&*store).await, ["t1"]);
        assert_eq!(scratch.outbox_claim("t1").await.0, None);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_task_gets_no_finished_event() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted(&*store, "t1").await;
        finish(&*store, "t1", claimed_by("a", TTL)).await;
        store.delete_task("t1").await.unwrap();
        let sink = Arc::new(Recorder::default());
        let a = delivery(&store, &sink, "a");

        a.deliver(event("t1")).unwrap().await.unwrap();

        assert_eq!(sink.attempts(), 0, "{}", scratch.name());
        assert!(pending(&*store).await.is_empty());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_that_failed_or_was_cancelled_sends_its_metadata_and_passthrough_once() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        for state in [TaskState::Failed, TaskState::Cancelled] {
            let case = format!("{}, {state:?}", scratch.name());
            let id = format!("{state:?}");
            planted_judge(&*store, &id).await;
            finish_judge(&*store, &id, state).await;
            let sink = Arc::new(Recorder::default());
            let a = delivery(&store, &sink, "a");

            a.deliver(event_of(&id, state)).unwrap().await.unwrap();

            assert_eq!(round(&a).await, 0, "{case}");
            let events = sink.events();
            assert_eq!(events.len(), 1, "{case}");
            assert_eq!(events[0].kind, EventKind::Finished, "{case}");
            assert_eq!(events[0].task.state, state, "{case}");
            assert_eq!(events[0].task.metadata, metadata(), "{case}");
            assert!(events[0].task.judgement.is_none(), "{case}");
            assert_eq!(events[0].passthrough, passthrough(), "{case}");
        }
    })
    .await;
}

#[tokio::test]
async fn an_event_whose_passthrough_could_not_be_read_is_sent_by_the_next_attempt_with_it() {
    let (logs, _guard) = Logs::capture(Level::TRACE);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted_judge(&*store, "t1").await;
        finish_judge(&*store, "t1", TaskState::Completed).await;
        let (stalled, gate) = Stalled::new(Arc::clone(&store));
        let stalled: Arc<dyn Storage> = Arc::new(stalled);
        gate.fail_call("passthrough", 0, 1);
        let sink = Arc::new(Recorder::default());
        let a = delivery(&stalled, &sink, "a");

        a.deliver(event("t1")).unwrap().await.unwrap();

        assert_eq!(sink.attempts(), 1, "{}", scratch.name());
        let events = sink.events();
        assert_eq!(events[0].attempt, 2, "{}", scratch.name());
        assert_eq!(events[0].passthrough, passthrough(), "{}", scratch.name());
        assert!(events[0].task.judgement.is_some(), "{}", scratch.name());
        assert!(pending(&*store).await.is_empty(), "{}", scratch.name());
    })
    .await;
    let failed = logs.lines("could not read the task's passthrough");
    assert!(!failed.is_empty());
    assert!(failed.iter().all(|line| line.contains("t1")), "{failed:?}");
    for secret in ["k3y", "valu3"] {
        assert_eq!(logs.lines(secret), Vec::<String>::new());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judges_event_handed_back_is_sent_by_another_instance_with_its_passthrough() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted_judge(&*store, "t1").await;
        finish_judge(&*store, "t1", TaskState::Completed).await;
        let refusing = Arc::new(Recorder::failing(3));
        let a = delivery(&store, &refusing, "a");
        a.deliver(event("t1")).unwrap().await.unwrap();
        assert_eq!(refusing.attempts(), 3, "{}", scratch.name());
        assert_eq!(pending(&*store).await, ["t1"], "{}", scratch.name());

        let sink = Arc::new(Recorder::default());
        let b = delivery(&store, &sink, "b");
        assert_eq!(round(&b).await, 1, "{}", scratch.name());

        let events = sink.events();
        assert_eq!(events.len(), 1, "{}", scratch.name());
        assert_eq!(events[0].passthrough, passthrough(), "{}", scratch.name());
        assert!(events[0].task.judgement.is_some(), "{}", scratch.name());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_deleted_fenced_or_purged_while_its_event_is_read_sends_nothing() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        // A completed judge's judgement is gone then, a failed one's
        // passthrough. A fenced one still has both.
        for state in [TaskState::Completed, TaskState::Failed] {
            for end in ["delete", "fence", "purge"] {
                let case = format!("{}, {state:?}, {end}", scratch.name());
                let id = format!("{state:?}-{end}");
                planted_judge(&*store, &id).await;
                finish_judge(&*store, &id, state).await;
                let (stalled, gate) = Stalled::new(Arc::clone(&store));
                let stalled: Arc<dyn Storage> = Arc::new(stalled);
                let sink = Arc::new(Recorder::default());
                let a = delivery(&stalled, &sink, "a");

                // Once the row and the results are read.
                gate.shut_after("results", false);
                let sending = a.deliver(event_of(&id, state)).unwrap();
                within("the results are read", || gate.is_shut()).await;
                match end {
                    "delete" => {
                        store.delete_task(&id).await.unwrap().unwrap();
                    }
                    "fence" => {
                        let subject = SubjectSecret::for_try().subject_key_hash("user-1");
                        let fenced = store.fence_subject(&subject, None, &OwnerScope::All);
                        assert!(fenced.await.unwrap().contains(&id), "{case}");
                        assert!(store.passthrough(&id).await.unwrap().is_some(), "{case}");
                    }
                    _ => {
                        store.purge_finished_before(i64::MAX).await.unwrap();
                        assert!(store.get_task(&id).await.unwrap().is_none(), "{case}");
                    }
                }
                gate.open();
                sending.await.unwrap();

                assert_eq!(sink.attempts(), 0, "{case}");
                assert!(pending(&*store).await.is_empty(), "{case}");
            }
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_classify_deleted_before_its_results_are_read_sends_nothing() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted_with_results(&*store, "t1").await;
        finish(&*store, "t1", claimed_by("a", TTL)).await;
        let (stalled, gate) = Stalled::new(Arc::clone(&store));
        let stalled: Arc<dyn Storage> = Arc::new(stalled);
        let sink = Arc::new(Recorder::default());
        let a = delivery(&stalled, &sink, "a");

        gate.shut_after("get_task", false);
        let sending = a.deliver(event("t1")).unwrap();
        within("the row is read", || gate.is_shut()).await;
        store.delete_task("t1").await.unwrap().unwrap();
        gate.open();
        sending.await.unwrap();

        assert_eq!(sink.attempts(), 0, "{}", scratch.name());
        assert!(pending(&*store).await.is_empty(), "{}", scratch.name());
    })
    .await;
}

/// A task `id` claimed as [`TOKEN`] under the plan `ordered` (`zeta`, then
/// `alpha`), both of its steps done: stored in slot order, `alpha` first.
async fn planted_with_results(store: &dyn Storage, id: &str) {
    let tiny = TinyLive::new(ORDERED);
    let plan = tiny.live.catalog.plan("ordered").unwrap().unwrap();
    let compiled = serde_json::to_vec(&plan).unwrap();
    let revision = blake3::hash(&compiled).to_hex().to_string();
    store.put_revision(&revision, &compiled).await.unwrap();
    let task = Task::new(id, TaskKind::Classify, &revision, RunProfile::Normal, None);
    let lease = Lease::new(TOKEN, "node-a", "p1", Duration::from_secs(60));
    let input = Input::Text("some text".into());
    store.create_plain(&task, input, Some(&lease)).await;
    let updates: Vec<_> = plan
        .steps()
        .map(|step| {
            let mut result = StepResult::queued(
                Unit::Part(0),
                step.name.clone(),
                step.model.clone(),
                step.from.clone(),
            );
            result.state = StepState::Done;
            (result.slot(), Update::new(&result, None))
        })
        .collect();
    let written = store
        .write_batch(id, Fence::Claim(TOKEN), &updates)
        .await
        .unwrap();
    assert!(written);
}

/// The steps of `task`'s results, in order.
fn steps(task: &Task) -> Vec<&str> {
    task.results.iter().map(|r| r.step.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_event_carries_the_stored_results_in_plan_order() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted_with_results(&*store, "t1").await;
        finish(&*store, "t1", claimed_by("a", TTL)).await;
        let sink = Arc::new(Recorder::default());
        let a = delivery(&store, &sink, "a");

        a.deliver(event("t1")).unwrap().await.unwrap();

        let events = sink.events();
        assert_eq!(events.len(), 1, "{}", scratch.name());
        assert_eq!(
            steps(&events[0].task),
            ["zeta", "alpha"],
            "{}",
            scratch.name()
        );
    })
    .await;
}

/// The push of `id`'s progress through `sink`, and the channel its bumps
/// come on.
fn pushing(
    store: &Arc<dyn Storage>, sink: &Arc<Recorder>, id: &str,
) -> (broadcast::Sender<WatchBump>, tokio::task::JoinHandle<()>) {
    pushing_into(store, sink, id, Arc::new(Metrics::new()))
}

/// [`pushing`], counting its sends in `metrics`.
fn pushing_into(
    store: &Arc<dyn Storage>, sink: &Arc<Recorder>, id: &str, metrics: Arc<Metrics>,
) -> (broadcast::Sender<WatchBump>, tokio::task::JoinHandle<()>) {
    let (bumps, watching) = broadcast::channel(16);
    let watch = ProgressWatch::new(store.clone(), id, watching);
    let push = ProgressPush::new(store.clone(), sink.clone(), id, watch, metrics).spawn();
    (bumps, push)
}

#[tokio::test(flavor = "multi_thread")]
async fn progress_events_go_to_the_sink_and_never_to_the_outbox() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted(&*store, "t1").await;
        let sink = Arc::new(Recorder::default());
        let (bumps, push) = pushing(&store, &sink, "t1");

        let moved = store
            .set_task_state("t1", TaskState::Processing, Fence::Claim(TOKEN))
            .await
            .unwrap();
        assert!(moved);
        bumps.send(WatchBump::task("t1")).unwrap();
        within("a progress event", || {
            sink.progress("t1") == [TaskState::Processing]
        })
        .await;

        let event = &sink.events()[0];
        assert_eq!(event.kind, EventKind::Progress);
        assert_eq!(event.attempt, 1);
        assert_eq!(event.passthrough, BTreeMap::new());
        assert_eq!(store.count_pending_events().await.unwrap(), 0);
        assert!(pending(&*store).await.is_empty(), "{}", scratch.name());

        finish(&*store, "t1", Delivery::Open { target: None }).await;
        bumps.send(WatchBump::task("t1")).unwrap();
        tokio::time::timeout(Duration::from_secs(10), push)
            .await
            .expect("the push ends once the task has finished")
            .unwrap();

        assert_eq!(
            sink.events().len(),
            1,
            "the end goes out from the outbox, not as a push"
        );
        assert_eq!(pending(&*store).await, ["t1"], "only the finish's own row");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judges_progress_event_carries_its_metadata_and_no_passthrough() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted_judge(&*store, "t1").await;
        let sink = Arc::new(Recorder::default());
        let (bumps, push) = pushing(&store, &sink, "t1");
        store
            .set_task_state("t1", TaskState::Processing, Fence::Claim(TOKEN))
            .await
            .unwrap();

        bumps.send(WatchBump::task("t1")).unwrap();
        within("a progress event", || !sink.events().is_empty()).await;

        let event = &sink.events()[0];
        assert_eq!(event.kind, EventKind::Progress, "{}", scratch.name());
        assert_eq!(event.task.metadata, metadata(), "{}", scratch.name());
        assert_eq!(event.passthrough, BTreeMap::new(), "{}", scratch.name());
        push.abort();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_progress_event_carries_the_stored_results_in_plan_order() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted_with_results(&*store, "t1").await;
        let sink = Arc::new(Recorder::default());
        let (bumps, push) = pushing(&store, &sink, "t1");
        store
            .set_task_state("t1", TaskState::Processing, Fence::Claim(TOKEN))
            .await
            .unwrap();

        bumps.send(WatchBump::task("t1")).unwrap();
        within("a progress event", || sink.attempts() == 1).await;

        let events = sink.events();
        assert_eq!(
            steps(&events[0].task),
            ["zeta", "alpha"],
            "{}",
            scratch.name()
        );
        push.abort();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_progress_event_is_not_sent_again_and_the_push_goes_on() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        planted(&*store, "t1").await;
        let sink = Arc::new(Recorder::failing(1));
        let (bumps, push) = pushing(&store, &sink, "t1");
        store
            .set_task_state("t1", TaskState::Processing, Fence::Claim(TOKEN))
            .await
            .unwrap();

        bumps.send(WatchBump::task("t1")).unwrap();
        within("the refused send", || sink.attempts() == 1).await;
        bumps.send(WatchBump::task("t1")).unwrap();
        within("the next push", || sink.attempts() == 2).await;

        assert_eq!(sink.progress("t1"), [TaskState::Processing]);
        assert_eq!(store.count_pending_events().await.unwrap(), 0);
        push.abort();
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_send_counts_as_a_delivery_by_its_event_and_outcome() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let store = scratch.store();
        let metrics = Arc::new(Metrics::new());
        let deliveries = || metrics.webhook_deliveries.snapshot();

        // A FINISHED event the receiver refuses once, then takes.
        planted(&*store, "t1").await;
        finish(&*store, "t1", claimed_by("a", TTL)).await;
        let finishing = Arc::new(Recorder::failing(1));
        let a = OutboxDelivery::new(
            store.clone(),
            finishing.clone(),
            "a",
            TTL,
            Lifecycle::new(),
            Arc::default(),
            Arc::clone(&metrics),
        )
        .with_backoff(vec![Duration::ZERO; 3]);
        a.deliver(event("t1")).unwrap().await.unwrap();
        assert_eq!(
            deliveries(),
            [(vec!["finished", "error"], 1), (vec!["finished", "ok"], 1)],
            "{name}"
        );

        // A PROGRESS event refused, then one taken.
        planted(&*store, "t2").await;
        let progressing = Arc::new(Recorder::failing(1));
        let (bumps, push) = pushing_into(&store, &progressing, "t2", Arc::clone(&metrics));
        store
            .set_task_state("t2", TaskState::Processing, Fence::Claim(TOKEN))
            .await
            .unwrap();
        bumps.send(WatchBump::task("t2")).unwrap();
        within("the refused send", || progressing.attempts() == 1).await;
        bumps.send(WatchBump::task("t2")).unwrap();
        // Counted once the send returns, just after the receiver saw it.
        within("both pushes counted", || deliveries().len() == 4).await;
        push.abort();
        assert_eq!(
            deliveries(),
            [
                (vec!["finished", "error"], 1),
                (vec!["finished", "ok"], 1),
                (vec!["progress", "error"], 1),
                (vec!["progress", "ok"], 1)
            ],
            "{name}"
        );
    })
    .await;
}
