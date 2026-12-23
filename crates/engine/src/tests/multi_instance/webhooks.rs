//! FINISHED webhooks with several instances: each event is in the outbox,
//! written with its task's finish, and sent by one instance at a time under
//! a delivery claim on the database; by another once that instance crashes
//! and its claim lapses, or once it gave up.

use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_domain::TaskState;
use apollo_domain::task::{RunProfile, Task, TaskKind};

use super::{Call, LEASE, Log, SHORT_LEASE, Sink, SinkKind, fleet_test, shared_fleet_test};
use crate::dto::EventKind;
use crate::testing::config::CLASSIFY;
use crate::testing::ppm;
use crate::webhook::WebhookSink;
use crate::webhook::dto::TaskEvent;

/// Redelivery rounds every second, to the fleet's receiver.
const REDELIVERY: &str = "[webhook]\nurl = \"http://127.0.0.1:9\"\nredelivery_secs = 1\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crashed_instances_webhook_is_sent_once_by_the_next_instance_to_start() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let a = fleet.start("a", &toml).await;
        let hold = a.hold_finished_webhook();
        let id = a.classify(ppm(8, 8, 1)).await;
        hold.entered("a sends the FINISHED webhook").await;
        // A dies mid-send, holding the delivery claim.
        a.crash();

        // B has no redelivery loop: its start sends what the crash stranded,
        // on a shared database once A's claim lapsed.
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        fleet.delivered("b", &id).await;
        b.idle().await;

        assert_eq!(
            fleet.log.finished(&id),
            [("b", TaskState::Completed)],
            "{backend}: the task's FINISHED webhooks"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crashed_instances_webhook_is_sent_once_by_a_running_instance_once_its_claim_lapses() {
    shared_fleet_test(async |fleet| {
        // B redelivers every second.
        let b = fleet
            .start("b", &format!("{REDELIVERY}{SHORT_LEASE}{CLASSIFY}"))
            .await;
        b.recover().await;
        let a = fleet.start("a", &format!("{SHORT_LEASE}{CLASSIFY}")).await;
        let hold = a.hold_finished_webhook();
        let id = a.classify(ppm(8, 8, 1)).await;
        hold.entered("a sends the FINISHED webhook").await;
        a.crash();

        fleet.delivered("b", &id).await;
        b.idle().await;
        assert_eq!(fleet.log.finished(&id), [("b", TaskState::Completed)]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_delivery_keeps_its_claim_through_another_instances_rounds() {
    shared_fleet_test(async |fleet| {
        let a = fleet.start("a", &format!("{SHORT_LEASE}{CLASSIFY}")).await;
        let b = fleet
            .start("b", &format!("{REDELIVERY}{SHORT_LEASE}{CLASSIFY}"))
            .await;
        b.recover().await;
        let hold = a.hold_finished_webhook();
        let id = a.classify(ppm(8, 8, 1)).await;
        hold.entered("a sends the FINISHED webhook").await;

        // A's send takes three leases, through B's redelivery rounds (B is
        // settled after the first): A's renewals keep the claim A's. A fixed
        // wait, for something that must not happen.
        tokio::time::sleep(3 * LEASE).await;
        let taken = fleet.log.delivery_claims("b", &id);
        hold.release();
        fleet.delivered("a", &id).await;
        a.idle().await;
        b.idle().await;

        assert_eq!(
            (taken, fleet.log.finished(&id)),
            (0, vec![("a", TaskState::Completed)]),
            "(B's claims of the delivery, the task's FINISHED webhooks)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_starting_instance_leaves_a_webhook_being_delivered() {
    shared_fleet_test(async |fleet| {
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        let a = fleet.start("a", &toml).await;
        let hold = a.hold_finished_webhook();
        let id = a.classify(ppm(8, 8, 1)).await;
        hold.entered("a sends the FINISHED webhook").await;

        // B starts while A's send is on its way, and settles: its start's
        // rounds find A's claim renewed. A fixed wait, for something that
        // must not happen.
        let b = fleet.start("b", &toml).await;
        b.recover().await;
        tokio::time::sleep(3 * LEASE).await;
        let taken = fleet.log.delivery_claims("b", &id);
        hold.release();
        fleet.delivered("a", &id).await;
        a.idle().await;
        b.idle().await;

        assert_eq!(
            (taken, fleet.log.finished(&id)),
            (0, vec![("a", TaskState::Completed)]),
            "(B's claims of the delivery, the task's FINISHED webhooks)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_the_receiver_refused_is_sent_by_the_next_round() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        // A's receiver refuses all three of A's attempts.
        let a = fleet.start_with("a", &toml, SinkKind::Refusing(3)).await;
        let id = a.classify(ppm(8, 8, 1)).await;
        fleet.handed_back("a", &id).await;

        let b = fleet.start("b", &toml).await;
        b.recover().await;
        fleet.delivered("b", &id).await;
        a.idle().await;
        b.idle().await;

        assert_eq!(
            fleet.log.finished(&id),
            [("b", TaskState::Completed)],
            "{backend}: the task's FINISHED webhooks"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_with_another_webhook_leaves_the_fleets_events() {
    shared_fleet_test(async |fleet| {
        let toml = format!("{REDELIVERY}{SHORT_LEASE}{CLASSIFY}");
        let a = fleet.start("a", &format!("{SHORT_LEASE}{CLASSIFY}")).await;
        let hold = a.hold_finished_webhook();
        let id = a.classify(ppm(8, 8, 1)).await;
        hold.entered("a sends the FINISHED webhook").await;
        a.crash();

        // B sends to another receiver: A's event isn't its to send, even once
        // A's claim has lapsed. A fixed wait, for something that must not
        // happen.
        let b = fleet
            .start_with("b", &toml, SinkKind::Target("test://other"))
            .await;
        b.recover().await;
        tokio::time::sleep(3 * LEASE).await;
        let (taken, sent) = (fleet.log.delivery_claims("b", &id), fleet.log.finished(&id));

        // C sends to the fleet's receiver, as A did.
        let c = fleet.start("c", &toml).await;
        c.recover().await;
        fleet.delivered("c", &id).await;
        c.idle().await;
        b.idle().await;

        assert_eq!(
            (taken, sent, fleet.log.finished(&id)),
            (0, vec![], vec![("c", TaskState::Completed)]),
            "(B's claims, the FINISHED webhooks before C, and after)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_with_webhooks_off_sends_none_and_leaves_none_of_its_own_pending() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        // A gives up on its event: it's pending, and anyone's to send.
        let a = fleet.start_with("a", &toml, SinkKind::Refusing(3)).await;
        let id = a.classify(ppm(8, 8, 1)).await;
        fleet.handed_back("a", &id).await;

        // B has webhooks off: it neither sends nor settles A's event, and its
        // own task's event isn't pending.
        let b = fleet.start_with("b", &toml, SinkKind::Off).await;
        b.recover().await;
        let own = b.classify(ppm(8, 8, 2)).await;
        let task = fleet.finished(&own).await;
        b.idle().await;
        let pending: Vec<String> = fleet
            .store
            .pending_events()
            .await
            .unwrap()
            .into_iter()
            .map(|event| event.task_id)
            .collect();
        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        assert_eq!(pending, [id.as_str()], "{backend}: the pending events");
        let sent = fleet.log.count(|who, c| {
            who == "b"
                && matches!(
                    c,
                    Call::Webhook(..) | Call::ClaimEvents(_) | Call::MarkDelivered(..)
                )
        });
        assert_eq!(sent, 0, "{backend}: B sent, claimed or settled a webhook");

        // A's event is still there to send.
        let c = fleet.start("c", &toml).await;
        c.recover().await;
        fleet.delivered("c", &id).await;
        a.idle().await;
        c.idle().await;
        assert_eq!(
            fleet.log.finished(&id),
            [("c", TaskState::Completed)],
            "{backend}: the FINISHED webhooks of A's task"
        );
    })
    .await;
}

#[tokio::test]
async fn a_refusing_sink_takes_progress_sends_without_using_a_refusal() {
    let log = Arc::new(Log::default());
    let sink =
        Sink::new("a", Arc::clone(&log), Arc::default(), SinkKind::Refusing(1)).expect("a sink");
    let task = Task::new("t", TaskKind::Classify, "r", RunProfile::Normal, None);
    let event = |kind| TaskEvent {
        kind,
        task: task.clone(),
        attempt: 1,
        passthrough: BTreeMap::new(),
    };

    let progress = sink.deliver(&event(EventKind::Progress)).await;
    let first = sink.deliver(&event(EventKind::Finished)).await;
    let second = sink.deliver(&event(EventKind::Finished)).await;
    assert_eq!(
        (progress.is_ok(), first.is_ok(), second.is_ok()),
        (true, false, true),
        "(the PROGRESS send, the first FINISHED send, the second) went through"
    );
    assert_eq!(log.finished("t"), [("a", TaskState::Queued)]);
}
