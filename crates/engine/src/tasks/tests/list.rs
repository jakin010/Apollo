//! Listing a page of tasks.

use std::collections::BTreeSet;
use std::sync::Arc;

use apollo_domain::MediaKind;
use apollo_domain::slot::Unit;
use apollo_domain::task::{RunProfile, StepState, Task, TaskKind, TaskState};
use apollo_storage::dto::TaskQuery;

use super::fixture::{
    NODE, finished, idle, node, plant, plant_judge, plant_policy, plant_task, ppm, screened,
    stalled, tiny,
};
use crate::tasks::TaskView;
use crate::testing::store::Scratch;

fn query(limit: usize) -> TaskQuery {
    TaskQuery {
        owner: None,
        states: Vec::new(),
        created_after: None,
        created_before: None,
        limit,
        after: None,
    }
}

#[tokio::test]
async fn a_page_lists_tasks_newest_first_with_their_results_and_the_next_continues_after_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        for id in ["t1", "t2", "t3"] {
            plant(store.as_ref(), &live, &folders, id, None).await;
        }
        let (scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );
        assert_eq!(scheduler.claim_pass().await.unwrap().len(), 3);
        for id in ["t1", "t2", "t3"] {
            finished(store.as_ref(), id).await;
        }
        idle(&scheduler).await;
        // Planted after the runs: newest, and never run.
        plant(store.as_ref(), &live, &folders, "t4", None).await;

        let first = tasks.list(&live, query(3)).await.unwrap();
        assert_eq!(first.tasks.len(), 3, "{}", scratch.name());
        assert_eq!(first.tasks[0].id, "t4", "newest first");
        assert!(first.tasks[0].results.is_empty(), "t4 never ran");
        let after = first.next.clone().expect("a next page");
        let second = tasks
            .list(
                &live,
                TaskQuery {
                    after: Some(after),
                    ..query(3)
                },
            )
            .await
            .unwrap();
        assert_eq!(second.tasks.len(), 1, "{}", scratch.name());
        assert_eq!(second.next, None, "the last page");

        let listed: Vec<&Task> = first.tasks.iter().chain(&second.tasks).collect();
        let ids: BTreeSet<&str> = listed.iter().map(|task| task.id.as_str()).collect();
        assert_eq!(ids, BTreeSet::from(["t1", "t2", "t3", "t4"]));
        for task in listed.iter().filter(|task| task.id != "t4") {
            assert_eq!(task.state, TaskState::Completed, "{}", task.id);
            assert_eq!(task.results.len(), 1, "{}", task.id);
            assert_eq!(task.results[0].state, StepState::Done);
            // As the default view reads it.
            let read = tasks.get(&live, &task.id, TaskView::Default).await;
            assert_eq!(&read.unwrap().unwrap().task, *task);
        }
    })
    .await;
}

#[tokio::test]
async fn a_list_keeps_to_the_querys_owner_and_states_and_names_tombstones_only_when_asked() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let image = ppm(2);
        for (id, owner) in [
            ("mine", Some("someone")),
            ("theirs", Some("other")),
            ("anon", None),
        ] {
            let task = Task::new(
                id,
                TaskKind::Classify,
                "",
                RunProfile::Normal,
                owner.map(str::to_string),
            );
            let media = (MediaKind::Image, image.as_slice());
            plant_task(
                store.as_ref(),
                &live,
                &folders,
                task,
                "classify",
                None,
                media,
            )
            .await;
        }
        let (_scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );
        tasks.delete(&live, "theirs").await.unwrap();

        let ids = async |query: TaskQuery| -> BTreeSet<String> {
            let page = tasks.list(&live, query).await.unwrap();
            page.tasks.into_iter().map(|task| task.id).collect()
        };
        let all = ids(query(10)).await;
        assert_eq!(
            all,
            BTreeSet::from(["mine".into(), "anon".into()]),
            "{}",
            scratch.name()
        );
        let owned = TaskQuery {
            owner: Some(Some("someone".to_string())),
            ..query(10)
        };
        assert_eq!(ids(owned).await, BTreeSet::from(["mine".into()]));
        let unowned = TaskQuery {
            owner: Some(None),
            ..query(10)
        };
        assert_eq!(ids(unowned).await, BTreeSet::from(["anon".into()]));
        let deleted = TaskQuery {
            states: vec![TaskState::Deleted],
            ..query(10)
        };
        assert_eq!(ids(deleted).await, BTreeSet::from(["theirs".into()]));
    })
    .await;
}

#[tokio::test]
async fn a_page_of_classify_and_judge_tasks_reads_each_revision_once() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        for id in ["c1", "c2"] {
            plant(store.as_ref(), &live, &folders, id, None).await;
        }
        let (counted, gate) = stalled(Arc::clone(&store), false);
        let (scheduler, tasks) = node(Arc::clone(&store), counted, &live, &folders, NODE);
        assert_eq!(scheduler.claim_pass().await.unwrap().len(), 2);
        for id in ["c1", "c2"] {
            finished(store.as_ref(), id).await;
        }
        idle(&scheduler).await;
        // Planted after the runs, so no pass claims them.
        let revision = plant_policy(store.as_ref()).await;
        for (id, unit) in [("j1", Unit::Field(0)), ("j2", Unit::Part(3))] {
            let results = [screened(unit, "spam"), screened(unit, "injection")];
            plant_judge(store.as_ref(), id, &revision, &results).await;
        }

        let before = gate.calls();
        let page = tasks.list(&live, query(10)).await.unwrap();
        assert_eq!(
            gate.calls() - before,
            1 + 4 + 2,
            "{}: the page, each task's results, the plan and the policy",
            scratch.name()
        );
        assert_eq!(page.tasks.len(), 4, "{}", scratch.name());
        for task in &page.tasks {
            let read: Vec<(&str, Unit)> = task
                .results
                .iter()
                .map(|result| (result.step.as_str(), result.unit))
                .collect();
            let expected = match task.id.as_str() {
                "j1" => vec![("injection", Unit::Field(0)), ("spam", Unit::Field(0))],
                "j2" => vec![("injection", Unit::Part(3)), ("spam", Unit::Part(3))],
                _ => vec![("vit", Unit::Part(0))],
            };
            assert_eq!(read, expected, "{}: {}", scratch.name(), task.id);
            // As the default view reads it.
            let read = tasks.get(&live, &task.id, TaskView::Default).await;
            assert_eq!(&read.unwrap().unwrap().task, task);
        }
    })
    .await;
}
