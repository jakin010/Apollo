use apollo_domain::task::{Progress, RunProfile, StepState, Task, TaskKind, TaskState};
use apollo_domain::value::Value;
use apollo_proto as pb;

use super::step_result::{done, gated, queued};
use super::value::scan;
use crate::convert::progress_to_proto;

#[test]
fn progress_counts_finished_steps_of_all_steps_and_keeps_the_queue_position() {
    let mut task = Task::new("t1", TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    task.state = TaskState::Processing;
    let mut running = queued("general", "general");
    running.state = StepState::Running;
    let mut failed = queued("extra", "extra");
    failed.state = StepState::Failed;
    task.results = vec![
        done("nsfw", "nsfw", Value::Scan(scan())),
        running,
        failed,
        gated("toxic", "toxic", "nsfw"),
        queued("pdq", "pdq"),
    ];
    let progress = progress_to_proto(Progress::new(&task, 0));
    assert_eq!(progress.state(), pb::TaskState::Processing);
    assert_eq!((progress.steps_done, progress.steps_total), (3, 5));
    assert_eq!(progress.queue_position, 0);
}

#[test]
fn a_queued_task_reports_its_place_in_the_queue() {
    let task = Task::new("t1", TaskKind::Classify, "rev-1", RunProfile::Normal, None);
    let progress = progress_to_proto(Progress {
        state: TaskState::Queued,
        steps_done: 0,
        steps_total: 4,
        queue_position: 12,
    });
    assert_eq!(
        (
            progress.state(),
            progress.steps_done,
            progress.steps_total,
            progress.queue_position
        ),
        (pb::TaskState::Queued, 0, 4, 12)
    );
    let progress = progress_to_proto(Progress::new(&task, 3));
    assert_eq!(
        (
            progress.steps_done,
            progress.steps_total,
            progress.queue_position
        ),
        (0, 0, 3)
    );
}
