use super::{Item, ItemState, Task};
use crate::task::{Input, TaskError, TaskState, Url};

#[test]
fn a_task_whose_only_item_failed_is_failed() {
    let mut item = Item::new(
        Input::Image(Url {
            main: "x".into(),
            fallback: None,
        }),
        vec!["m".into()],
        None,
    );
    item.state = ItemState::Failed;
    item.error = Some(TaskError::fetch("unreachable"));
    let mut task = Task::new("t", vec![item.clone()], None);
    assert_eq!(task.state_from_items(), TaskState::Failed);
    task.state = TaskState::Failed;
    assert_eq!(task.error().unwrap().message, "unreachable");

    item.state = ItemState::Completed;
    task.items.push(item);
    assert_eq!(task.state_from_items(), TaskState::Completed);
}

#[test]
fn finished_item_states_are_terminal() {
    for state in [
        ItemState::Completed,
        ItemState::Failed,
        ItemState::Cancelled,
    ] {
        assert!(state.is_terminal(), "{state:?}");
    }
    for state in [
        ItemState::Queued,
        ItemState::Processing,
        ItemState::Retrying,
    ] {
        assert!(!state.is_terminal(), "{state:?}");
    }
}
