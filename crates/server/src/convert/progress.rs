use apollo_domain::task::Progress;
use apollo_proto as pb;

use super::task::task_state_to_proto;

pub(crate) fn progress_to_proto(progress: Progress) -> pb::Progress {
    pb::Progress {
        state: task_state_to_proto(progress.state) as i32,
        steps_done: progress.steps_done,
        steps_total: progress.steps_total,
        queue_position: progress.queue_position,
    }
}
