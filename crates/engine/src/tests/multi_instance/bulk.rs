//! Instances whose bulk limits are full: they still take, claim and run
//! interactive work.

use apollo_domain::TaskState;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::WorkClass;

use super::origin::Arrival;
use super::{
    Fleet, Instance, Origin, Reply, SHORT_LEASE, fleet_test, shared_fleet_test, wait_until,
};
use crate::error::{EngineError, Overload};
use crate::lifecycle::Engine;
use crate::testing::config::CLASSIFY;
use crate::testing::ppm;

/// One bulk task runs beside one other task, and one more may wait.
const BULK_LIMITS: &str = "[app]\nmax_concurrent = 2\nmax_concurrent_bulk = 1\n\
                           max_pending_bulk = 2\n";

fn toml() -> String {
    format!("{SHORT_LEASE}{BULK_LIMITS}{CLASSIFY}")
}

/// Asserts that `instance` refuses one more bulk task.
async fn assert_bulk_full(instance: &Instance<Engine>, origin: &Origin) {
    let refused = instance
        .classify_url(&origin.url("/refused.ppm"), WorkClass::Bulk)
        .await;
    assert!(
        matches!(
            refused,
            Err(EngineError::Overloaded {
                reason: Overload::Bulk,
                ..
            })
        ),
        "{}: {refused:?}",
        instance.who
    );
}

/// The bulk tasks that fill the instances' limits, and the downloads that
/// hold them.
#[derive(Default)]
struct Backlog {
    tasks: Vec<String>,
    downloads: Vec<Arrival>,
}

impl Backlog {
    /// Fills both bulk limits of `instance`: one task runs until its
    /// download is answered, one waits for its place.
    async fn fill(&mut self, instance: &Instance<Engine>, origin: &Origin) {
        let who = instance.who;
        for n in 1..=2 {
            let url = origin.url(&format!("/bulk-{who}-{n}.ppm"));
            let id = instance.classify_url(&url, WorkClass::Bulk).await;
            self.tasks.push(id.unwrap());
        }
        self.downloads
            .push(origin.next(&format!("{who} runs a bulk task")).await);
        assert_bulk_full(instance, origin).await;
    }

    /// The next download of `path`; those of bulk tasks stay unanswered.
    async fn next_of(&mut self, origin: &Origin, path: &str, what: &str) -> Arrival {
        loop {
            let download = origin.next(what).await;
            if download.path == path {
                return download;
            }
            self.downloads.push(download);
        }
    }

    /// How many of the tasks are in `state`.
    async fn count(&self, fleet: &Fleet, state: TaskState) -> usize {
        let mut count = 0;
        for id in &self.tasks {
            count += usize::from(fleet.task(id).await.state == state);
        }
        count
    }

    /// Answers every download until all the tasks have completed.
    async fn complete(self, fleet: &Fleet, origin: &Origin) {
        let answer = |download: Arrival| download.reply(Reply::Body(ppm(8, 8, 1)));
        self.downloads.into_iter().for_each(answer);
        for id in &self.tasks {
            wait_until(format!("bulk task {id} finishes"), async || {
                if let Some(download) = origin.next_within(super::LEASE / 20).await {
                    answer(download);
                }
                fleet.task(id).await.state.is_terminal()
            })
            .await;
            let task = fleet.task(id).await;
            assert_eq!(task.state, TaskState::Completed, "{task:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instances_full_of_bulk_work_accept_and_run_interactive_work() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        let origin = Origin::start();
        let a = fleet.start_handle("a", &toml()).await;
        let b = fleet.start_handle("b", &toml()).await;
        let mut backlog = Backlog::default();
        for instance in [&a, &b] {
            backlog.fill(instance, &origin).await;
        }

        for instance in [&a, &b] {
            let plan = PlanChoice::Named("classify".into());
            let id = instance.classify(plan, ppm(8, 8, 1)).await;
            let task = fleet.finished(&id).await;
            assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
            fleet.delivered(instance.who, &id).await;
            assert_eq!(
                fleet.log.finished(&id),
                [(instance.who, TaskState::Completed)],
                "{backend}"
            );
        }
        // The place the interactive task left is not for a second bulk task.
        assert_eq!(
            backlog.count(fleet, TaskState::Queued).await,
            2,
            "{backend}: one bulk task waits on each instance"
        );

        backlog.complete(fleet, &origin).await;
        a.idle().await;
        b.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instances_full_of_bulk_work_take_over_the_interactive_task_a_crash_left() {
    shared_fleet_test(async |fleet| {
        let origin = Origin::start();
        let a = fleet.start_handle("a", &toml()).await;
        let b = fleet.start_handle("b", &toml()).await;
        let mut backlog = Backlog::default();
        for instance in [&a, &b] {
            instance.recover().await;
            backlog.fill(instance, &origin).await;
        }

        let c = fleet.start_handle("c", &toml()).await;
        let left = c
            .classify_url(&origin.url("/left.ppm"), WorkClass::Interactive)
            .await
            .unwrap();
        let _download = backlog
            .next_of(&origin, "/left.ppm", "c downloads the input")
            .await;
        c.crash();

        let download = backlog
            .next_of(&origin, "/left.ppm", "a or b takes the task over")
            .await;
        for instance in [&a, &b] {
            assert_bulk_full(instance, &origin).await;
        }
        download.reply(Reply::Body(ppm(8, 8, 1)));
        let task = fleet.finished(&left).await;
        assert_eq!((task.state, task.attempts), (TaskState::Completed, 1));

        backlog.complete(fleet, &origin).await;
        a.idle().await;
        b.idle().await;
    })
    .await;
}
