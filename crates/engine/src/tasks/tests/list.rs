//! Listing a page of tasks.

use std::collections::BTreeSet;
use std::sync::Arc;

use apollo_domain::MediaKind;
use apollo_domain::slot::Unit;
use apollo_domain::task::{RunProfile, StepState, Task, TaskKind, TaskState};
use apollo_storage::StorageError;
use apollo_storage::dto::{Finish, TaskQuery};
use apollo_storage::store::Storage;

use super::fixture::{
    NODE, finish_judge, finished, idle, judgement, node, plant, plant_judge, plant_judged,
    plant_policy, plant_task, ppm, screened, stalled, tiny, until,
};
use crate::error::EngineError;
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

fn ids(tasks: &[Task]) -> Vec<&str> {
    tasks.iter().map(|task| task.id.as_str()).collect()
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
async fn a_page_of_classify_and_judge_tasks_reads_its_judgements_and_each_revision_once() {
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
            plant_judged(store.as_ref(), id, &revision, &results).await;
        }
        let stored = store.list_tasks(&query(10)).await.unwrap().tasks;

        let before = gate.calls();
        let page = tasks.list(&live, query(10)).await.unwrap();
        assert_eq!(
            gate.calls() - before,
            1 + 4 + 1 + 2,
            "{}: the page, each task's results, the judgements, the plan and the policy",
            scratch.name()
        );
        assert_eq!(page.tasks.len(), 4, "{}", scratch.name());
        assert_eq!(ids(&page.tasks), ids(&stored), "{}", scratch.name());
        for task in &page.tasks {
            let is_judge = task.kind == TaskKind::Judge;
            let concluded = is_judge.then(|| judgement(&task.id));
            assert!(task.judgement == concluded, "{}: {task:?}", scratch.name());
            assert_eq!(task.field_names.is_empty(), !is_judge, "{}", task.id);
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

/// Lists the completed judges `j1` and `j2` and the queued `waiting`, running
/// `meanwhile` between the read of their rows and results and the read of the
/// judgements.
async fn list_while(scratch: &Scratch, meanwhile: impl AsyncFnOnce(&dyn Storage)) -> Vec<Task> {
    let (live, folders) = tiny("");
    let store = scratch.store();
    let revision = plant_policy(store.as_ref()).await;
    let results = [screened(Unit::Field(0), "spam")];
    for id in ["j1", "j2"] {
        plant_judged(store.as_ref(), id, &revision, &results).await;
    }
    plant_judge(store.as_ref(), "waiting", &revision, &[]).await;
    let (held, gate) = stalled(Arc::clone(&store), false);
    let (_scheduler, tasks) = node(Arc::clone(&store), held, &live, &folders, NODE);
    gate.hold_call("judgements");
    let (page, ()) = tokio::join!(tasks.list(&live, query(10)), async {
        let asked = until(async || gate.calls() == 1 + 3 + 1).await;
        assert!(asked, "the judgements were never asked for");
        meanwhile(store.as_ref()).await;
        gate.release_call();
    });
    page.unwrap().tasks
}

#[tokio::test]
async fn a_judge_deleted_while_its_page_is_read_is_listed_as_its_tombstone() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let page = list_while(scratch, async |store: &dyn Storage| {
            store.delete_task("j1").await.unwrap();
        })
        .await;
        let listed: BTreeSet<&str> = ids(&page).into_iter().collect();
        assert_eq!(listed, BTreeSet::from(["j1", "j2", "waiting"]));
        for task in &page {
            let name = scratch.name();
            match task.id.as_str() {
                "j1" => {
                    let tombstone = scratch.store().get_task("j1").await.unwrap();
                    assert_eq!(Some(task), tombstone.as_ref(), "{name}");
                }
                "j2" => assert!(task.judgement == Some(judgement("j2")), "{name}: {task:?}"),
                _ => assert!(task.judgement.is_none(), "{name}: {task:?}"),
            }
        }
    })
    .await;
}

#[tokio::test]
async fn judges_purged_while_their_page_is_read_are_left_out_of_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let page = list_while(scratch, async |store: &dyn Storage| {
            assert_eq!(store.purge_finished_before(i64::MAX).await.unwrap(), 2);
        })
        .await;
        assert_eq!(ids(&page), ["waiting"], "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn pages_read_at_any_moment_of_a_purge_never_fail() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        for i in 0..100 {
            plant_judged(store.as_ref(), &format!("j{i}"), "policy-1", &[]).await;
        }
        let (_scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );
        let purge = async { store.purge_finished_before(i64::MAX).await.unwrap() };
        let reads = async {
            loop {
                let page = tasks.list(&live, query(100)).await;
                let page = page.unwrap_or_else(|e| panic!("{}: {e}", scratch.name()));
                if page.tasks.is_empty() {
                    break;
                }
            }
        };
        let (purged, ()) = tokio::join!(purge, reads);
        assert_eq!(purged, 100, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_page_with_a_completed_judge_without_a_judgement_is_a_corrupt_error_naming_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        plant_judged(store.as_ref(), "whole", "policy-1", &[]).await;
        plant_judge(store.as_ref(), "bare", "policy-1", &[]).await;
        finish_judge(store.as_ref(), "bare", &Finish::new(TaskState::Completed)).await;
        let (_scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );

        let error = tasks.list(&live, query(10)).await.unwrap_err();
        assert!(
            matches!(&error, EngineError::Storage(StorageError::Corrupt(problem))
                if problem == "task `bare` is completed and has no stored judgement"),
            "{}: {error:?}",
            scratch.name()
        );
    })
    .await;
}
