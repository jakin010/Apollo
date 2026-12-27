//! Deadlines across instances: an overdue task whose holder is gone is failed
//! by any instance that is left, once.

use std::time::Duration;

use apollo_domain::TaskState;

use super::{Origin, SHORT_LEASE, scratch_fleet_test};
use crate::testing::config::{CLASSIFY, WITHOUT_VIT};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_overdue_task_of_a_crashed_instance_is_failed_once_by_instances_without_its_model() {
    scratch_fleet_test(async |fleet, scratch| {
        let origin = Origin::start();
        let backend = fleet.backend;
        let a = fleet.start("a", &format!("{SHORT_LEASE}{CLASSIFY}")).await;
        let id = a.classify_url(&origin.url("/t.ppm")).await;
        let _download = origin.next("a downloads the input").await;
        a.crash();
        scratch.pass_deadline(&id, Duration::from_secs(1)).await;
        let due = fleet.task(&id).await;

        // On a shared database both look for it at the same time; only one
        // process may open a SQLite file.
        let without_model = format!("{SHORT_LEASE}{WITHOUT_VIT}");
        let mut left = vec![fleet.start("b", &without_model).await];
        if fleet.store.several_mains() {
            left.push(fleet.start("c", &without_model).await);
        }
        for instance in &left {
            // Alone on its database it frees the crashed claim at its start.
            let freed = usize::from(!fleet.store.several_mains());
            assert_eq!(instance.recover().await, freed, "{backend}");
        }
        let task = fleet.finished(&id).await;
        for instance in &left {
            instance.idle().await;
        }

        assert_eq!(task.state, TaskState::Failed, "{backend}: {task:?}");
        // As running or as waiting: its claim may be freed first.
        let ends = [due.cut_off_error(), due.waited_out_error()].map(Some);
        assert!(ends.contains(&task.error), "{backend}: {task:?}");
        assert_eq!(task.attempts, 1, "{backend}: a crash counts one attempt");
        assert_eq!(fleet.log.finishes(&id), 1, "{backend}: finishes");
        for instance in &left {
            assert_eq!(fleet.log.batches(instance.who, &id), 0, "{backend}");
        }
        let finished = fleet.log.finished(&id);
        assert_eq!(finished.len(), 1, "{backend}: {finished:?}");
        assert_eq!(finished[0].1, TaskState::Failed, "{backend}");
    })
    .await;
}
