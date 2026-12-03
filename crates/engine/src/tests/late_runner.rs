use apollo_domain::{Item, ItemState, ModelState, Task, TaskState};
use apollo_storage::Fence;

use crate::Submission;
use crate::testing::{Fixture, NSFW, PLANTED, image, task};

#[tokio::test]
async fn a_late_runner_leaves_a_finished_task_as_it_ended() {
    let f = Fixture::with_config(NSFW).await;
    let late = |id: &str| {
        let mut t = task(id, TaskState::Processing, ItemState::Queued, None);
        t.items[0].models = vec!["nsfw".into()];
        t.items[0].input = Submission::local_file().input;
        t
    };
    // Each finished after this runner loaded it: one cancelled (elsewhere,
    // so this engine has no signal for it), one completed.
    for id in ["cancelled", "completed"] {
        f.storage.create_task(&late(id), None, None).await.unwrap();
    }
    assert!(f.storage.cancel_task_if_active("cancelled").await.unwrap());
    assert!(
        f.storage
            .set_task_state("completed", TaskState::Completed, Fence::Unchecked)
            .await
            .unwrap()
    );

    for id in ["cancelled", "completed"] {
        f.engine.run_resumed(late(id)).await;
    }
    let cancelled = f.storage.get_task("cancelled").await.unwrap().unwrap();
    assert_eq!(
        cancelled.state,
        TaskState::Cancelled,
        "the start write lost"
    );
    assert!(cancelled.finished_at.is_some());
    // Its item is finished, as cancelled, without being run (its refused
    // input would have failed it).
    assert_eq!(cancelled.items[0].state, ItemState::Cancelled);
    let completed = f.storage.get_task("completed").await.unwrap().unwrap();
    assert_eq!(completed.state, TaskState::Completed);
    assert_eq!(completed.items[0].state, ItemState::Queued, "nothing ran");
    assert_eq!(f.engine.status().await.items_in_flight, 0);
}

#[tokio::test]
async fn a_late_runner_leaves_a_finished_item_alone() {
    let f = Fixture::with_config(NSFW).await;
    // This runner's copy says queued; meanwhile another runner finished it.
    let mut late = Task::new(
        "t",
        vec![Item::new(image(), vec!["nsfw".into()], None)],
        None,
    );
    late.items[0].input = Submission::local_file().input;
    f.storage.create_task(&late, None, None).await.unwrap();
    assert!(
        f.storage
            .set_item_state(
                "t",
                0,
                ItemState::Completed,
                None,
                Fence::Unchecked,
                PLANTED
            )
            .await
            .unwrap()
    );

    f.engine.run_resumed(late).await;
    let stored = f.storage.get_task("t").await.unwrap().unwrap();
    // Had it run, its refused input would have failed it.
    assert_eq!(stored.items[0].state, ItemState::Completed);
    assert_eq!(stored.items[0].error, None);
    assert!(
        stored.items[0]
            .results
            .values()
            .all(|r| r.state != ModelState::Failed),
        "{stored:?}"
    );
    assert_eq!(stored.state, TaskState::Completed, "the rollup still runs");
}
