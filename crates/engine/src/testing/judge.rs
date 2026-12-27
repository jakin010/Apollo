use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::Input;
use apollo_domain::TaskState;
use apollo_domain::place::Place;
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::subject::{PartContent, Subject, SubjectField, SubjectPart};
use apollo_domain::task::{RunProfile, Task, TaskKind, WorkClass};
use apollo_storage::dto::{NewJudge, NewTask, TaskInput};
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Delivery, Fence, Finished, TaskLease};

use super::{WAIT, offline_engine_with_secret, wait_within};
use crate::lifecycle::{Engine, Lifecycle};
use crate::webhook::WebhookSink;

/// Stores the task `id` of the judge `judge` (none: a row that names no
/// judge) over one field, held with `lease` (none: it waits). Its
/// policy `revision` is not stored.
pub(crate) async fn plant_judge(
    store: &dyn Storage, id: &str, judge: Option<&str>, revision: &str,
    lease: Option<&TaskLease<'_>>,
) {
    let task = Task {
        judge: judge.map(|name| name.parse().unwrap()),
        class: WorkClass::Bulk,
        ..Task::new(id, TaskKind::Judge, revision, RunProfile::Normal, None)
    };
    let subject = Subject {
        fields: vec![SubjectField {
            name: "bio".parse().unwrap(),
            text: "a bio".into(),
        }],
        parts: Vec::new(),
        attributes: BTreeMap::new(),
    };
    let secret = SubjectSecret::for_try();
    let new = NewJudge {
        subject_key_hash: secret.subject_key_hash("user-1"),
        secret_id: secret.id().clone(),
        deadline: Duration::from_secs(3600),
        refs: Vec::new(),
    };
    let waits = NewTask {
        place: Place::Main,
        run_on: None,
        max_wait: new.deadline,
        head_start: Duration::ZERO,
        pin: None,
    };
    store
        .store_task(&task, &TaskInput::new(subject), Some(&new), &waits, lease)
        .await
        .unwrap();
}

/// Stores the Classify `id` over `input`, in `state` and without results.
pub(crate) async fn plant_source(
    store: &dyn Storage, id: &str, owner: Option<&str>, profile: RunProfile, input: Input,
    state: TaskState,
) {
    let owner = owner.map(str::to_string);
    let task = Task::new(id, TaskKind::Classify, "revision", profile, owner);
    store.create_plain(&task, input, None).await;
    match state {
        TaskState::Queued => {}
        TaskState::Processing => store.hold_plain(id, Fence::Unchecked).await,
        TaskState::Completed | TaskState::Failed | TaskState::Cancelled => {
            let finished = store
                .finish_plain(id, state, None, Fence::Unchecked, Delivery::Off)
                .await;
            assert_eq!(finished, Finished::Written);
        }
        TaskState::Deleted => {
            store.delete_task(id).await.unwrap().unwrap();
        }
    }
}

/// A subject with a part `p<index>` per source.
pub(crate) fn subject_of(sources: &[&str]) -> Subject {
    let part = |(index, source): (usize, &&str)| SubjectPart {
        id: format!("p{index}").parse().unwrap(),
        role: "post".into(),
        parent: None,
        created_at: None,
        content: PartContent::Source((*source).into()),
    };
    Subject {
        parts: sources.iter().enumerate().map(part).collect(),
        ..Subject::default()
    }
}

/// The subject secret of 32 times the character `fill`.
pub(crate) fn secret(fill: &str) -> SubjectSecret {
    SubjectSecret::from_file_bytes(fill.repeat(32).as_bytes()).unwrap()
}

/// The serving engine over `config` on `store` with `secret`.
pub(crate) fn judging(config: Config, store: Arc<dyn Storage>, secret: SubjectSecret) -> Engine {
    judging_to(config, store, None, Some(secret))
}

/// [`judging`], its webhooks going to `sink`; without a `secret` it takes no
/// judges.
pub(crate) fn judging_to(
    config: Config, store: Arc<dyn Storage>, sink: Option<Arc<dyn WebhookSink>>,
    secret: Option<SubjectSecret>,
) -> Engine {
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let config = Arc::new(config);
    offline_engine_with_secret(config, store, sink, "node".into(), lifecycle, secret).unwrap()
}

/// Waits until `engine` knows that its database accepts its secret.
pub(crate) async fn secret_accepted(engine: &Engine) {
    let watch = engine.secret_watch().unwrap();
    assert!(wait_within(WAIT, || watch.problem().is_none()).await);
}
