use std::path::PathBuf;
use std::time::Duration;

use apollo_domain::{Input, Item, ItemState, MediaKind, Task, TaskState};

use super::image;

/// What a planted terminal write records about the finished webhook:
/// pending, for any receiver, nobody's to deliver.
pub(crate) const PLANTED: apollo_storage::Delivery<'static> =
    apollo_storage::Delivery::Open { target: None };

pub(crate) fn task(
    id: &str, state: TaskState, item_state: ItemState, upload: Option<PathBuf>,
) -> Task {
    let input = match upload {
        Some(path) => Input::Bytes {
            path,
            kind: MediaKind::Image,
        },
        None => image(),
    };
    let mut item = Item::new(input, vec!["m".into()], None);
    item.state = item_state;
    let mut task = Task::new(id, vec![item], None);
    task.state = state;
    task
}

/// The claim of a run that crashed: never handed back.
pub(crate) fn crashed_claim() -> apollo_storage::Lease<'static> {
    apollo_storage::Lease {
        token: "crashed",
        node: "gone",
        process: "p",
        ttl: Duration::from_secs(60),
    }
}
