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

/// One bulk task runs beside one other task on each instance, and as many may
/// wait in all as there are `instances`.
fn toml(instances: usize) -> String {
    format!(
        "{SHORT_LEASE}[app]\nmax_concurrent = 2\nmax_concurrent_bulk = 1\n\
         max_pending_bulk = {instances}\n{CLASSIFY}"
    )
}

/// Asserts that `instance` refuses one more bulk task, once it has counted what
/// waits.
async fn assert_bulk_full(instance: &Instance<Engine>, origin: &Origin) {
    let who = instance.who;
    wait_until(format!("{who} has counted what waits"), async || {
        let bulk = instance.engine().lifecycle().load().bulk;
        bulk.slots_waiting >= bulk.max_pending
    })
    .await;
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
        "{who}: {refused:?}"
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
    /// One bulk task for each of `instances` to run until its download is
    /// answered, and behind them one more each that waits.
    async fn fill(instances: &[&Instance<Engine>], origin: &Origin) -> Self {
        let mut backlog = Self::default();
        for part in ["runs", "waits"] {
            for instance in instances {
                let who = instance.who;
                let url = origin.url(&format!("/bulk-{who}-{part}.ppm"));
                let id = instance.classify_url_with_room(&url, WorkClass::Bulk);
                backlog.tasks.push(id.await);
                if part == "runs" {
                    let download = origin.next("a bulk task runs").await;
                    backlog.downloads.push(download);
                }
            }
        }
        backlog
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
        // One process owns a SQLite file.
        let names = ["a", "b"].into_iter();
        let count = if fleet.store.several_mains() { 2 } else { 1 };
        let mut instances = Vec::new();
        for who in names.take(count) {
            let instance = fleet.start_handle(who, &toml(count)).await;
            instance.recover().await;
            instances.push(instance);
        }
        let all: Vec<_> = instances.iter().collect();
        let backlog = Backlog::fill(&all, &origin).await;

        for instance in &instances {
            assert_bulk_full(instance, &origin).await;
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
            count,
            "{backend}: one bulk task waits for each instance"
        );

        backlog.complete(fleet, &origin).await;
        for instance in &instances {
            instance.idle().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instances_full_of_bulk_work_take_the_interactive_task_a_stop_left() {
    shared_fleet_test(async |fleet| {
        let origin = Origin::start();
        let a = fleet.start_handle("a", &toml(2)).await;
        let b = fleet.start_handle("b", &toml(2)).await;
        a.recover().await;
        b.recover().await;

        // Before bulk work waits, whose turn c's slot would be.
        let c = fleet.start_handle("c", &toml(2)).await;
        let left = c
            .classify_url(&origin.url("/left.ppm"), WorkClass::Interactive)
            .await
            .unwrap();
        let _download = origin.next("c downloads the input").await;
        let mut backlog = Backlog::fill(&[&a, &b], &origin).await;
        c.give_back().await;

        let download = backlog
            .next_of(&origin, "/left.ppm", "a or b takes the task")
            .await;
        for instance in [&a, &b] {
            assert_bulk_full(instance, &origin).await;
        }
        download.reply(Reply::Body(ppm(8, 8, 1)));
        let task = fleet.finished(&left).await;
        assert_eq!((task.state, task.attempts), (TaskState::Completed, 0));

        backlog.complete(fleet, &origin).await;
        a.idle().await;
        b.idle().await;
    })
    .await;
}
