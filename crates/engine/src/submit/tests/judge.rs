use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use apollo_config::{Config, TriggerConfig};
use apollo_domain::plan::PlanChoice;
use apollo_domain::subject::{
    AttributeValue, PartContent, ReadState, Subject, SubjectField, SubjectPart,
};
use apollo_domain::task::{RunProfile, Task, TaskKind, TaskState, WorkClass};
use apollo_domain::{Input, Label, Url};
use apollo_policy::Policy;
use apollo_storage::dto::{Freed, OwnerScope, RequestMatch, TaskSpec};
use apollo_storage::store::Storage;
use apollo_storage::testing::StorageTestExt;
use apollo_storage::{Delivery, Fence, Finished, StorageError};

use crate::error::{EngineError, Overload};
use crate::judge::SecretWatch;
use crate::live::{LabelState, Live};
use crate::scheduler::Start;
use crate::submit::{
    Claim, Classified, ClassifySubmission, Content, JudgeSubmission, RunsSubmitted, Submit,
};
use crate::testing::config::{JUDGED, config_in, policy_with};
use crate::testing::fixture::Fixture;
use crate::testing::held_create::HeldCreate;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::testing::{
    StallGate, Stalled, Unrun, WAIT, judging, plant_judge, plant_source, secret, wait_within,
};
use crate::uploads::Uploads;

/// Added to [`JUDGED`]: small limits, and a model on the database list `abuse`.
const LIMITS: &str = r#"
    [limits]
    max_subject_parts = 4
    max_text = "64b"
    max_subject_bytes = "150b"
    [models.known]
    architecture = "pdq"
    hash_source = "database"
    list = "abuse"
    emit_hashes = true
    categories = { 1 = "abuse" }
    max_distance = 31
"#;

/// What no error, log line or `Debug` may show.
const MARKER: &str = "s3cret";

/// The policy of the tests: a source without results is taken, and nudity has
/// the trigger of `vit`.
fn partial() -> String {
    policy_with(
        "    fields = [\"bio\"]\n    roles = [\"post\"]\n",
        r#"
    on_missing = "partial"
    fields = ["bio", "username"]
    roles = ["post"]
    [attributes]
    followers = "integer"
    rate = "number"
    verified = "boolean"
    note = "text"
"#,
    )
    .replace(", trigger = 0.85", "")
}

/// [`partial`], whose images also need a result of `known`.
fn listed() -> String {
    partial().replace(
        "require = [{ model = \"vit\" }]",
        "require = [{ model = \"vit\" }, { model = \"known\" }]",
    )
}

fn set_policy(config: &mut Config, policy: &str) {
    let judge = config.judges.get_mut("profiles").unwrap();
    judge.set_policy_text(policy);
}

/// The trigger [`partial`] takes from `vit`.
fn set_trigger(config: &mut Config) {
    config.models.get_mut("vit").unwrap().trigger = Some(TriggerConfig {
        labels: vec![1],
        threshold: 0.625,
    });
}

fn vit_labels_from_repo(config: &mut Config) {
    let vit = config.models.get_mut("vit").unwrap();
    vit.path = None;
    vit.id2label = None;
    vit.repo = "test/vit".into();
}

/// An instance that takes `alice`'s judges.
struct Node {
    live: Arc<Live>,
    submit: Submit,
    // The folders its config names.
    _tiny: TinyLive,
}

impl Node {
    /// Under the subject secret `secret(fill)`.
    fn new(store: Arc<dyn Storage>, fill: &str) -> Self {
        Self::with(store, fill, |_| {})
    }

    /// [`Node::new`] with another config.
    fn with(store: Arc<dyn Storage>, fill: &str, change: impl FnOnce(&mut Config)) -> Self {
        let tiny = TinyLive::new(&format!("{LIMITS}{JUDGED}"));
        let live = tiny.rebuilt(|config| {
            set_trigger(config);
            set_policy(config, &partial());
            change(config);
        });
        let secret = secret(fill);
        let watch = SecretWatch::new(secret.id().clone(), Arc::clone(&store), "node", WAIT);
        let live = Arc::new(live.unwrap());
        let uploads = Uploads::from_config(&live.config);
        let submit = Unrun::AtOnce.submit_under(store, Arc::clone(&live), uploads);
        let submit = submit.with_judges(Some(secret), Some(Arc::new(watch)), Arc::default());
        Self {
            live,
            submit,
            _tiny: tiny,
        }
    }

    async fn judge(&self, submission: JudgeSubmission) -> Result<Classified, EngineError> {
        let scope = OwnerScope::Owner("alice".into());
        self.submit
            .judge(&self.live, submission, Some("alice".into()), &scope)
            .await
    }

    async fn classify(&self, request_id: &str) -> Result<Classified, EngineError> {
        let submission = ClassifySubmission {
            plan: PlanChoice::Named("classify".into()),
            content: Content::Input(image()),
            profile: RunProfile::Normal,
            class: WorkClass::Interactive,
            request_id: Some(request_id.into()),
            metadata: BTreeMap::new(),
            expected_blake3: None,
            expected_size: None,
        };
        self.submit
            .classify(&self.live, submission, Some("alice".into()))
            .await
    }

    /// The unfinished tasks of the judge `profiles`, as this node counts them.
    fn places(&self) -> usize {
        let numbers = self.submit.counts.numbers();
        numbers.map_or(0, |numbers| {
            assert_eq!((numbers.interactive, numbers.bulk), (0, 0));
            let profiles = numbers.judges.get(&"profiles".parse().unwrap());
            profiles.map_or(0, |judge| judge.unfinished)
        })
    }
}

fn image() -> Input {
    Input::Image(Url {
        main: format!("https://example.com/{MARKER}.png"),
        fallback: None,
    })
}

fn field(name: &str, text: &str) -> SubjectField {
    SubjectField {
        name: name.parse().unwrap(),
        text: text.into(),
    }
}

fn part(id: &str, content: PartContent) -> SubjectPart {
    SubjectPart {
        id: id.parse().unwrap(),
        role: "post".into(),
        parent: None,
        created_at: None,
        content,
    }
}

fn text_part(id: &str, text: &str) -> SubjectPart {
    part(id, PartContent::Text(text.into()))
}

fn source_part(id: &str, task_id: &str) -> SubjectPart {
    part(id, PartContent::Source(task_id.into()))
}

/// A request the policy takes: a bio and a post, no source.
fn request() -> JudgeSubmission {
    JudgeSubmission {
        judge: "profiles".parse().unwrap(),
        subject_key: format!("{MARKER}-user").try_into().unwrap(),
        subject: Subject {
            fields: vec![field("bio", "a s3cret bio")],
            parts: vec![text_part("p1", "a s3cret post")],
            attributes: BTreeMap::from([("followers".into(), AttributeValue::Integer(3))]),
        },
        metadata: BTreeMap::from([("ref".into(), "s3cret-42".into())]),
        passthrough: BTreeMap::from([("case".into(), "s3cret-7".into())]),
        request_id: None,
        deadline_seconds: None,
    }
}

fn keyed(request_id: &str) -> JudgeSubmission {
    JudgeSubmission {
        request_id: Some(request_id.into()),
        ..request()
    }
}

/// [`keyed`], with the photo `source` as its second part.
fn with_source(request_id: &str, source: &str) -> JudgeSubmission {
    let mut request = keyed(request_id);
    request.subject.parts.push(source_part("p2", source));
    request
}

/// `alice`'s ended Classify of an image, without results.
async fn plant_photo(store: &dyn Storage, id: &str) {
    let (owner, profile) = (Some("alice"), RunProfile::Normal);
    plant_source(store, id, owner, profile, image(), TaskState::Completed).await;
}

/// How many tasks are stored, tombstones too.
async fn stored(store: &dyn Storage) -> u64 {
    let counts = store.count_tasks_by_state().await.unwrap();
    counts.into_iter().map(|(_, count)| count).sum()
}

async fn found(store: &dyn Storage, request_id: &str) -> Option<RequestMatch> {
    let found = store.task_by_request(Some("alice"), request_id).await;
    found.unwrap()
}

fn precondition(result: Result<Classified, EngineError>) -> String {
    match result {
        Err(EngineError::Precondition(message)) => message,
        other => panic!("not a failed precondition: {other:?}"),
    }
}

fn unavailable(result: Result<Classified, EngineError>) -> String {
    match result {
        Err(EngineError::JudgeUnavailable(message)) => message,
        other => panic!("not an unavailable judge: {other:?}"),
    }
}

fn conflict(result: Result<Classified, EngineError>) -> String {
    match result {
        Err(error @ EngineError::RequestConflict { .. }) => error.to_string(),
        other => panic!("not a conflict: {other:?}"),
    }
}

/// Why an instance under `ours` can't judge on a database that remembers
/// `stored`.
fn differs(ours: &str, stored: &str) -> String {
    format!(
        "the subject secret (key id `{}`) isn't the one the database remembers (key id `{}`); \
         run `apollo accept-secret` to accept it",
        secret(ours).id().as_str(),
        secret(stored).id().as_str()
    )
}

/// Waits until `calls` calls have reached the store behind `gate`.
async fn until_calls(gate: &StallGate, calls: usize) {
    let reached = wait_within(WAIT, || gate.calls() >= calls).await;
    assert!(reached, "{} of {calls} calls", gate.calls());
}

#[tokio::test]
async fn a_repeat_returns_the_first_task_whatever_became_of_its_source_its_judge_and_itself() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let node = Node::new(scratch.store(), "1");
        plant_photo(&*store, "photo").await;
        let first = node.judge(with_source("r", "photo")).await.unwrap();
        assert!(!first.existing);
        let repeated = async |node: &Node, case: &str| {
            let repeat = node.judge(with_source("r", "photo")).await;
            let repeat = repeat.unwrap_or_else(|e| panic!("{}, {case}: {e}", scratch.name()));
            assert_eq!((&repeat.id, repeat.existing), (&first.id, true), "{case}");
            assert!(repeat.claim.is_none(), "{case}");
        };
        repeated(&node, "unfinished").await;
        // 0 asks for the default deadline, as leaving it out does.
        let zero = JudgeSubmission {
            deadline_seconds: Some(0),
            ..with_source("r", "photo")
        };
        assert!(node.judge(zero).await.unwrap().existing);

        store.delete_task("photo").await.unwrap().unwrap();
        repeated(&node, "source deleted").await;
        let gone = node.judge(with_source("new", "photo")).await;
        assert!(matches!(gone, Err(EngineError::UnknownSource(_))));

        let finished = store
            .finish_plain(
                &first.id,
                TaskState::Failed,
                None,
                Fence::Unchecked,
                Delivery::Off,
            )
            .await;
        assert_eq!(finished, Finished::Written);
        repeated(&node, "failed").await;
        assert_eq!(node.places(), 1, "a repeat takes no place");

        let reloaded = Node::with(scratch.store(), "1", |config| {
            set_policy(config, &partial().replace("severity = 50", "severity = 55"));
        });
        repeated(&reloaded, "another policy").await;
        let unloaded = Node::with(scratch.store(), "1", |config| {
            set_policy(config, &listed());
        });
        unavailable(unloaded.judge(keyed("new")).await);
        repeated(&unloaded, "judge unavailable").await;
        let removed = Node::with(scratch.store(), "1", |config| config.judges.clear());
        let unknown = removed.judge(keyed("new")).await;
        assert!(matches!(unknown, Err(EngineError::UnknownJudge(_))));
        repeated(&removed, "judge removed").await;

        store
            .replace_secret_id(secret("2").id(), "n")
            .await
            .unwrap();
        repeated(&node, "key ids differ").await;
        assert_eq!(stored(&*store).await, 2, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_request_id_with_other_content_conflicts_naming_the_kind_that_holds_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let node = Node::new(scratch.store(), "1");
        node.judge(keyed("judged")).await.unwrap();
        let classified = node.classify("classified").await.unwrap();
        let max_wait = Some(Duration::from_secs(24 * 3600));
        assert_eq!(classified.claim.unwrap().ends_in, max_wait);

        let mut other = keyed("judged");
        other.subject.fields[0].text = "another bio".into();
        let judged = "request_id `judged` belongs to a judge task with other content";
        assert_eq!(conflict(node.judge(other).await), judged);
        assert_eq!(conflict(node.classify("judged").await), judged);
        assert_eq!(
            conflict(node.judge(keyed("classified")).await),
            "request_id `classified` belongs to a classify task with other content"
        );
        assert_eq!(stored(&*store).await, 2, "{}", scratch.name());
        assert_eq!(node.places(), 1);
    })
    .await;
}

#[tokio::test]
async fn a_request_id_of_a_deleted_task_is_refused_whatever_the_request_and_the_secret() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let node = Node::new(scratch.store(), "1");
        let first = node.judge(keyed("r")).await.unwrap();
        store.delete_task(&first.id).await.unwrap().unwrap();
        let deleted = format!("task `{}` was deleted; use a new request_id", first.id);
        let mut other = keyed("r");
        other.subject.fields[0].text = "another bio".into();
        assert_eq!(precondition(node.judge(keyed("r")).await), deleted);
        assert_eq!(precondition(node.judge(other).await), deleted);
        assert_eq!(precondition(node.classify("r").await), deleted);
        let another = Node::new(scratch.store(), "2");
        assert_eq!(precondition(another.judge(keyed("r")).await), deleted);

        let classified = node.classify("c").await.unwrap();
        store.delete_task(&classified.id).await.unwrap().unwrap();
        assert_eq!(
            precondition(node.judge(keyed("c")).await),
            format!("task `{}` was deleted; use a new request_id", classified.id),
            "{}",
            scratch.name()
        );
    })
    .await;
}

#[tokio::test]
async fn a_repeat_under_another_secret_is_refused_for_good_only_once_that_secret_is_accepted() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let old = Node::new(scratch.store(), "1");
        let new = Node::new(scratch.store(), "2");
        let first = old.judge(keyed("r")).await.unwrap();
        for request in [keyed("r"), keyed("new"), request()] {
            assert_eq!(unavailable(new.judge(request).await), differs("2", "1"));
        }

        store
            .replace_secret_id(secret("2").id(), "n")
            .await
            .unwrap();
        assert_eq!(
            precondition(new.judge(keyed("r")).await),
            "the server's subject secret changed; use a new request_id"
        );
        assert!(!new.judge(keyed("new")).await.unwrap().existing);

        // The first instance still knows its own tasks, and takes no new one.
        assert_eq!(old.judge(keyed("r")).await.unwrap().id, first.id);
        let mut other = keyed("r");
        other.metadata.clear();
        conflict(old.judge(other).await);
        for request in [keyed("new"), keyed("another"), request()] {
            assert_eq!(unavailable(old.judge(request).await), differs("1", "2"));
        }
        assert_eq!(stored(&*store).await, 2, "{}", scratch.name());
        // The new instance counted the first task as well: both wait.
        assert_eq!((old.places(), new.places()), (1, 2));
    })
    .await;
}

/// What a request under one id came to that raced another one for it, both
/// past their look for the id before either stored its task: the task that was
/// stored, and the other's answer.
async fn racing(
    scratch: &Scratch, other: impl AsyncFnOnce(&Node) -> Result<Classified, EngineError>,
    calls: usize,
) -> (Classified, Result<Classified, EngineError>) {
    let inner = scratch.store();
    inner
        .publish_secret_id(secret("1").id(), "n")
        .await
        .unwrap();
    let (stalled, gate) = Stalled::new(inner);
    let store: Arc<dyn Storage> = Arc::new(stalled);
    let (a, b) = (Node::new(Arc::clone(&store), "1"), Node::new(store, "1"));
    gate.hold_call("store_task");
    let (first, second, ()) = tokio::join!(a.judge(keyed("r")), other(&b), async {
        until_calls(&gate, calls).await;
        gate.release_call();
    });
    assert_eq!(stored(&*scratch.store()).await, 1, "{}", scratch.name());
    match (first, second) {
        (Ok(first), other) if !first.existing => {
            assert_eq!(b.places(), 0);
            (first, other)
        }
        (other, Ok(second)) if !second.existing => {
            assert_eq!(a.places(), 0);
            (second, other)
        }
        neither => panic!("neither stored its task: {neither:?}"),
    }
}

/// The calls of a judge without sources: the stored key id, the look for the
/// `request_id`, three counts, the revision and the task.
const JUDGE_CALLS: usize = 7;

#[tokio::test]
async fn requests_racing_for_one_request_id_make_one_task_and_the_other_reads_the_same_table() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let same = async |node: &Node| node.judge(keyed("r")).await;
        let (first, repeat) = racing(scratch, same, 2 * JUDGE_CALLS).await;
        assert_eq!(repeat.unwrap().id, first.id);
    })
    .await;
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let other = async |node: &Node| {
            let mut other = keyed("r");
            other.passthrough.clear();
            node.judge(other).await
        };
        let (_, refused) = racing(scratch, other, 2 * JUDGE_CALLS).await;
        conflict(refused);
    })
    .await;
    Scratch::on_every_backend(async |scratch: &Scratch| {
        // A Classify reads no key id.
        let classify = async |node: &Node| node.classify("r").await;
        let (first, refused) = racing(scratch, classify, 2 * JUDGE_CALLS - 1).await;
        let kind = scratch.store().get_task(&first.id).await.unwrap();
        let kind = kind.unwrap().kind.as_str();
        assert_eq!(
            conflict(refused),
            format!("request_id `r` belongs to a {kind} task with other content")
        );
    })
    .await;
}

#[tokio::test]
async fn a_request_whose_id_is_taken_under_a_secret_accepted_meanwhile_is_unavailable_here() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        store
            .publish_secret_id(secret("1").id(), "n")
            .await
            .unwrap();
        let (stalled, gate) = Stalled::new(scratch.store());
        let old = Node::new(Arc::new(stalled), "1");
        let new = Node::new(scratch.store(), "2");
        gate.hold_call("store_task");
        let (refused, ()) = tokio::join!(old.judge(keyed("r")), async {
            until_calls(&gate, JUDGE_CALLS).await;
            let accepted = store.replace_secret_id(secret("2").id(), "n").await;
            accepted.unwrap();
            assert!(!new.judge(keyed("r")).await.unwrap().existing);
            gate.release_call();
        });
        assert_eq!(unavailable(refused), differs("1", "2"));
        assert_eq!((old.places(), new.places()), (0, 1), "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_judge_that_cant_take_work_is_refused_with_its_reason_and_no_task() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let node = |change: fn(&mut Config)| Node::with(scratch.store(), "1", change);

    let ready = node(|_| {});
    let other = JudgeSubmission {
        judge: "other".parse().unwrap(),
        ..request()
    };
    let unknown = ready.judge(other).await.unwrap_err();
    assert!(matches!(unknown, EngineError::UnknownJudge(_)));
    assert_eq!(unknown.to_string(), "judge `other` is not configured");

    // An instance without a secret, as one without judges may be.
    let bare = Unrun::submit_to(scratch.store());
    let scope = OwnerScope::All;
    let unknown = bare.judge(&ready.live, request(), None, &scope).await;
    assert!(matches!(unknown, Err(EngineError::UnknownJudge(_))));

    let another_secret = Node::new(scratch.store(), "2");
    assert_eq!(
        unavailable(another_secret.judge(request()).await),
        differs("2", "1")
    );

    let late = node(vit_labels_from_repo);
    assert_eq!(
        unavailable(late.judge(request()).await),
        "`profiles`: the policy waits for the labels of `vit`"
    );
    let labels = LabelState::Known(Label::indexed(&["cat".to_string()]));
    let repo = &late.live.labels;
    repo.set_repo_state("test/vit", "main", &labels);
    let misfit = "`profiles`: its policy doesn't fit its models' labels";
    assert_eq!(unavailable(late.judge(request()).await), misfit);

    // Also for a subject whose sources don't need the list.
    let unloaded = node(|config| set_policy(config, &listed()));
    assert_eq!(
        unavailable(unloaded.judge(request()).await),
        "`profiles`: blocklist `abuse` isn't loaded"
    );

    assert_eq!(stored(&*store).await, 0);
    for node in [&ready, &another_secret, &late, &unloaded] {
        assert_eq!(node.places(), 0);
    }
    ready.judge(request()).await.unwrap();
}

#[tokio::test]
async fn a_subject_the_policy_or_a_limit_refuses_stores_nothing_and_is_not_repeated_in_the_error() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let node = Node::new(scratch.store(), "1");
    let refuse = async |message: &str, change: fn(&mut JudgeSubmission)| {
        let mut request = keyed("r");
        change(&mut request);
        let error = node.judge(request).await.expect_err(message);
        assert!(matches!(error, EngineError::Invalid(_)), "{error:?}");
        assert_eq!(error.to_string(), message);
        assert!(!message.contains(MARKER));
        assert_eq!(node.places(), 0, "{message}");
        assert_eq!(stored(&*store).await, 0, "{message}");
    };

    refuse("fields[1] is not a field of judge `profiles`", |r| {
        r.subject.fields.push(field("s3cret", "x"));
    })
    .await;
    refuse("fields[1] has the same name as fields[0]", |r| {
        r.subject.fields.push(field("bio", "x"));
    })
    .await;
    refuse("parts[0].role is not a role of judge `profiles`", |r| {
        r.subject.parts[0].role = MARKER.into();
    })
    .await;
    refuse("parts[1] has the same id as parts[0], `p1`", |r| {
        r.subject.parts.push(text_part("p1", "x"));
    })
    .await;
    refuse("parts[1] has the same task_ref as parts[0]", |r| {
        r.subject.parts = vec![source_part("a", MARKER), source_part("b", MARKER)];
    })
    .await;
    refuse("parts[0].parent_id names no part of the request", |r| {
        r.subject.parts[0].parent = Some(MARKER.parse().unwrap());
    })
    .await;
    refuse("parts[0].parent_id makes the part its own ancestor", |r| {
        r.subject.parts[0].parent = Some("p1".parse().unwrap());
    })
    .await;
    refuse(
        "`attributes` has a key judge `profiles` doesn't declare",
        |r| {
            let attributes = &mut r.subject.attributes;
            attributes.insert(MARKER.into(), AttributeValue::Boolean(true));
        },
    )
    .await;
    refuse("attribute `followers` must be an integer", |r| {
        let attributes = &mut r.subject.attributes;
        attributes.insert("followers".into(), AttributeValue::Text(MARKER.into()));
    })
    .await;
    refuse("attribute `rate` must be a finite number", |r| {
        let attributes = &mut r.subject.attributes;
        attributes.insert("rate".into(), AttributeValue::Number(f64::NAN));
    })
    .await;
    const NOTHING: &str =
        "the subject has nothing to judge: no text that isn't blank, and no task_ref";
    refuse(NOTHING, |r| {
        r.subject.fields.clear();
        r.subject.parts.clear();
    })
    .await;
    refuse(NOTHING, |r| {
        r.subject.fields[0].text = " \n".into();
        r.subject.parts[0].content = PartContent::Text(String::new());
    })
    .await;

    refuse(
        "the subject has 5 parts, over the limit of 4 ([limits].max_subject_parts)",
        |r| {
            for id in ["a", "b", "c", "d"] {
                r.subject.parts.push(text_part(id, "x"));
            }
        },
    )
    .await;
    refuse(
        "the text of fields[0] is 66 bytes, over the 64-byte limit ([limits].max_text)",
        |r| r.subject.fields[0].text = MARKER.repeat(11),
    )
    .await;
    refuse(
        "the text of parts[0] (`p1`) is 66 bytes, over the 64-byte limit ([limits].max_text)",
        |r| r.subject.parts[0].content = PartContent::Text(MARKER.repeat(11)),
    )
    .await;
    refuse(
        "attribute `note` is 66 bytes, over the 64-byte limit ([limits].max_text)",
        |r| {
            let note = AttributeValue::Text(MARKER.repeat(11));
            r.subject.attributes.insert("note".into(), note);
        },
    )
    .await;
    // 64 of the bio, 64 of the post and 2 of its id, 17 of `followers`, and 4
    // of `note`.
    refuse(
        "the subject is 151 bytes, over the 150-byte limit ([limits].max_subject_bytes)",
        |r| {
            r.subject.fields[0].text = "x".repeat(64);
            r.subject.parts[0].content = PartContent::Text("x".repeat(64));
            let note = AttributeValue::Text(String::new());
            r.subject.attributes.insert("note".into(), note);
        },
    )
    .await;
    refuse(
        "`deadline_seconds` is 3601, over the maximum of 3600 of judge `profiles`",
        |r| r.deadline_seconds = Some(3601),
    )
    .await;

    // Each limit itself is allowed: 64 + 66 + 17 bytes and three empty parts.
    let mut largest = keyed("r");
    largest.subject.fields[0].text = "x".repeat(64);
    largest.subject.parts[0].content = PartContent::Text("x".repeat(64));
    for id in ["a", "b", "c"] {
        largest.subject.parts.push(text_part(id, ""));
    }
    largest.deadline_seconds = Some(3600);
    let largest = node.judge(largest).await.unwrap();
    assert_eq!(
        largest.claim.unwrap().ends_in,
        Some(Duration::from_secs(3600))
    );
}

#[tokio::test]
async fn past_max_queued_a_judge_is_refused_before_its_sources_are_read() {
    let scratch = Scratch::sqlite().await;
    let node = Node::with(scratch.store(), "1", |config| {
        config.judges.get_mut("profiles").unwrap().max_queued = 1;
    });
    node.judge(keyed("first")).await.unwrap();
    let refused = node.judge(with_source("second", "nowhere")).await;
    let Err(EngineError::Overloaded { reason, message }) = refused else {
        panic!("not refused as overloaded: {refused:?}");
    };
    assert_eq!(reason, Overload::Judge);
    assert_eq!(
        message,
        "judge `profiles` is full (1 tasks unfinished, limit 1)"
    );
    assert!(node.judge(keyed("first")).await.unwrap().existing);
    assert_eq!(found(&*scratch.store(), "second").await, None);
    assert_eq!(node.places(), 1);
}

#[tokio::test]
async fn a_source_the_judge_cant_use_is_refused_through_the_engine_and_counted_as_invalid() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let folders = TinyLive::new("").into_shared().1;
        let mut config = config_in(folders.dir(), folders.models(), JUDGED);
        set_trigger(&mut config);
        set_policy(
            &mut config,
            &partial().replace("on_missing = \"partial\"", "on_missing = \"fail\""),
        );
        config.judges.get_mut("profiles").unwrap().max_queued = 1;
        let engine = judging(config.clone(), scratch.store(), secret("1"));

        let (normal, done) = (RunProfile::Normal, TaskState::Completed);
        let video = Input::Video(Url {
            main: "https://example.com/v.mp4".into(),
            fallback: None,
        });
        let text = Input::Text(MARKER.into());
        for (id, owner, profile, input, state) in [
            ("bobs", "bob", normal, image(), done),
            ("running", "alice", normal, image(), TaskState::Processing),
            ("tuning", "alice", RunProfile::Calibration, image(), done),
            ("text", "alice", normal, text, done),
            ("video", "alice", normal, video, done),
            ("bare", "alice", normal, image(), done),
        ] {
            plant_source(&*store, id, Some(owner), profile, input, state).await;
        }
        plant_judge(&*store, "judged", Some("gone"), "policy-1", None).await;
        let before = stored(&*store).await;

        let scope = OwnerScope::Owner("alice".into());
        let judge = async |source: &str, scope: &OwnerScope| {
            let request = with_source("r", source);
            engine.judge(request, Some("alice".into()), scope).await
        };
        let not_found = "parts[1] (`p2`): task not found";
        let cases = [
            ("bobs", &scope, not_found),
            ("nowhere", &scope, not_found),
            // `plant_judge`'s task has no owner.
            ("judged", &scope, not_found),
            (
                "judged",
                &OwnerScope::All,
                "parts[1] (`p2`): a Judge task can't be a source",
            ),
            (
                "running",
                &scope,
                "parts[1] (`p2`): the task hasn't ended yet",
            ),
            (
                "tuning",
                &scope,
                "parts[1] (`p2`): a task run with the calibration profile can't be a source",
            ),
            (
                "text",
                &scope,
                "parts[1] (`p2`): the task classified a text; send the text itself",
            ),
            (
                "video",
                &scope,
                "parts[1] (`p2`): the policy names no results for a source of kind `video`",
            ),
        ];
        let refusals = cases.len() + 1;
        for (source, scope, message) in cases {
            let error = judge(source, scope).await.unwrap_err();
            assert_eq!(error.to_string(), message, "{source}");
            let not_found = matches!(error, EngineError::UnknownSource(_));
            assert_eq!(not_found, message.ends_with("not found"), "{error:?}");
        }
        let missing = judge("bare", &scope).await.unwrap_err();
        assert!(
            matches!(missing, EngineError::Precondition(_)),
            "{missing:?}"
        );
        let message = missing.to_string();
        assert!(message.contains("parts[1] (`p2`)"), "{message}");
        assert!(message.contains("`vit`"), "{message}");

        assert_eq!(stored(&*store).await, before, "{}", scratch.name());
        // No refusal kept the judge's only place.
        let accepted = engine.judge(keyed("r"), Some("alice".into()), &scope).await;
        let accepted = accepted.unwrap();
        assert!(!accepted.existing);
        let metrics = engine.metrics_text().await;
        let counted = format!("apollo_submissions_total{{outcome=\"invalid\"}} {refusals}");
        assert!(metrics.contains(&counted), "{metrics}");
        engine.shutdown().await;
        // The limit counts every instance's tasks.
        store.delete_task(&accepted.id).await.unwrap();

        // The same source under `partial`.
        set_policy(&mut config, &partial());
        let engine = judging(config, scratch.store(), secret("1"));
        let request = with_source("partial", "bare");
        let judged = engine.judge(request, Some("alice".into()), &scope).await;
        let judged = judged.unwrap();
        assert!(!judged.existing);
        let refs = store.task_refs(&judged.id).await.unwrap();
        let copy = refs[0].copy.as_ref().unwrap();
        assert_eq!(copy.results[0].state, ReadState::Missing);
        let metrics = engine.metrics_text().await;
        let counted = "apollo_submissions_total{outcome=\"accepted\"} 1";
        assert!(metrics.contains(counted), "{metrics}");
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn a_stored_judge_has_its_policy_pinned_its_subject_its_sources_and_its_deadline() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let node = Node::new(scratch.store(), "1");
        plant_photo(&*store, "a").await;
        plant_photo(&*store, "b").await;
        let submission = || {
            let mut request = with_source("r", "a");
            request.subject.parts.push(source_part("p3", "b"));
            request.deadline_seconds = Some(120);
            request
        };
        let judged = node.judge(submission()).await.unwrap();

        let task = store.get_task(&judged.id).await.unwrap().unwrap();
        assert_eq!(
            (task.kind, task.state),
            (TaskKind::Judge, TaskState::Processing)
        );
        assert_eq!(task.judge, Some("profiles".parse().unwrap()));
        assert_eq!(task.class, WorkClass::Bulk);
        assert_eq!(task.profile, RunProfile::Normal);
        assert_eq!(task.owner.as_deref(), Some("alice"));
        assert_eq!(task.request_id.as_deref(), Some("r"));
        assert_eq!(task.metadata, submission().metadata);
        // The two times are of different clocks on SurrealDB.
        let left = task.deadline_at.unwrap() - task.created_at;
        assert!((115..=125).contains(&left), "{left} s");
        assert_eq!(
            judged.claim.unwrap().ends_in,
            Some(Duration::from_secs(120))
        );
        assert!(scratch.lease(&judged.id).await.1, "{}", scratch.name());

        let input = store.task_input(&judged.id).await.unwrap().unwrap();
        assert!(input.input == TaskSpec::Subject(submission().subject));
        let passthrough = store.passthrough(&judged.id).await.unwrap();
        assert_eq!(passthrough, Some(submission().passthrough));
        let refs = store.task_refs(&judged.id).await.unwrap();
        let sources: Vec<_> = refs
            .iter()
            .map(|r| (r.part, r.source_id.as_str(), r.copy.is_some()))
            .collect();
        assert_eq!(sources, [(1, "a", true), (2, "b", true)]);

        let ours = secret("1");
        let found = found(&*store, "r").await.unwrap();
        assert_eq!(found.secret_id.as_ref(), Some(ours.id()));
        let key = ours.subject_key_hash("s3cret-user");
        let of_subject = store.subject_tasks(&key, None, &OwnerScope::All).await;
        assert_eq!(of_subject.unwrap(), [judged.id]);

        let bytes = store.revision(&task.revision).await.unwrap().unwrap();
        let pinned = Policy::from_json(std::str::from_utf8(&bytes).unwrap()).unwrap();
        let judge = node.live.judges.get(&"profiles".parse().unwrap()).unwrap();
        assert_eq!(Some(&pinned), judge.policy());
        assert_eq!(pinned.revision(), task.revision);
        // The policy names no trigger for it: it is the model's own.
        let nudity = &pinned.probes_of(&"vit".parse().unwrap())[0];
        assert_eq!(nudity.trigger, 0.625);
    })
    .await;
}

#[tokio::test]
async fn a_source_deleted_before_the_create_lands_leaves_its_ref_without_a_copy() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        plant_photo(&*store, "gone").await;
        plant_photo(&*store, "kept").await;
        let (stalled, gate) = Stalled::new(scratch.store());
        let store_held = Arc::new(stalled);
        let node = Node::new(store_held, "1");
        gate.hold_call("store_task");
        let mut request = with_source("r", "gone");
        request.subject.parts.push(source_part("p3", "kept"));
        let (judged, ()) = tokio::join!(node.judge(request), async {
            // Its key id is read and stored, and its sources take two reads.
            until_calls(&gate, JUDGE_CALLS + 3).await;
            store.delete_task("gone").await.unwrap().unwrap();
            gate.release_call();
        });
        let refs = store.task_refs(&judged.unwrap().id).await.unwrap();
        let copies: Vec<_> = refs
            .iter()
            .map(|r| (r.source_id.as_str(), r.copy.is_some()))
            .collect();
        let expected = [("gone", false), ("kept", true)];
        assert_eq!(copies, expected, "{}", scratch.name());
    })
    .await;
}

/// Keeps what submissions hand over, and runs nothing.
#[derive(Default)]
struct Handed(Mutex<Vec<(String, Claim)>>);

impl Handed {
    fn take(&self) -> Vec<(String, Claim)> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl RunsSubmitted for Handed {
    fn start_now(&self, _task: &Task, _models: &[String]) -> Option<Start> {
        Some(Start::unlimited())
    }

    fn run_submitted(&self, task: &Task, claim: Claim, _start: Start) {
        let mut handed = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        handed.push((task.id.clone(), claim));
    }

    fn give_up(&self, _task_id: &str, _token: String, _freed: Freed) {}

    fn task_waits(&self) {}
}

#[tokio::test]
async fn a_judge_whose_caller_hangs_up_while_it_is_stored_is_still_stored_and_handed_over() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (stalled, gate) = Stalled::new(scratch.store());
        let mut node = Node::new(Arc::new(stalled), "1");
        let handed = Arc::new(Handed::default());
        node.submit.runs = Arc::clone(&handed) as _;
        gate.hold_call("store_task");
        tokio::select! {
            judged = node.judge(keyed("r")) => panic!("the create was not held: {judged:?}"),
            // The first read of the key id also stores it.
            () = until_calls(&gate, JUDGE_CALLS + 1) => {}
        }
        assert!(handed.take().is_empty());
        gate.release_call();

        let mut runs = Vec::new();
        let ran = wait_within(WAIT, || {
            runs.extend(handed.take());
            !runs.is_empty()
        });
        assert!(ran.await, "{}", scratch.name());
        let found = found(&*scratch.store(), "r").await.unwrap();
        let [(id, claim)] = &runs[..] else {
            panic!("handed over more than once");
        };
        assert_eq!(*id, found.task_id);
        assert_eq!(claim.ends_in, Some(Duration::from_secs(600)));
        assert_eq!(node.places(), 1);
    })
    .await;
}

#[tokio::test]
async fn a_judge_whose_create_fails_gives_its_place_back_and_leaves_its_request_id_free() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (held, release) = HeldCreate::new(scratch.store(), true);
        release.add_permits(1);
        let failing = Node::new(Arc::new(held), "1");
        let failed = failing.judge(keyed("r")).await;
        assert!(
            matches!(failed, Err(EngineError::Storage(StorageError::Surreal(_)))),
            "{}: {failed:?}",
            scratch.name()
        );
        assert_eq!(failing.places(), 0);
        let node = Node::new(scratch.store(), "1");
        assert!(!node.judge(keyed("r")).await.unwrap().existing);
    })
    .await;
}

#[tokio::test]
async fn the_fixture_takes_judges_for_a_config_that_has_them() {
    let folders = TinyLive::new("").into_shared().1;
    let config = config_in(folders.dir(), folders.models(), JUDGED);
    let fixture = Fixture::new(config).await.unwrap();
    let mut request = keyed("r");
    request.subject.attributes.clear();
    let judged = fixture.judge(request).await.unwrap();
    assert!(!judged.existing);
    let task = fixture.finished(&judged.id).await;
    assert_eq!(task.kind, TaskKind::Judge);
    fixture.idle().await.unwrap();
}

#[test]
fn the_request_hash_covers_every_field_but_the_request_id() {
    let hash = |request: &JudgeSubmission| request.request_hash(&secret("1"));
    let base = || {
        let mut request = request();
        request.subject.fields.push(field("username", "ann"));
        request.subject.parts.push(text_part("p2", "x"));
        request
    };
    let reference = hash(&base());
    assert_eq!(
        hash(&JudgeSubmission {
            request_id: Some("r".into()),
            deadline_seconds: Some(0),
            ..base()
        }),
        reference
    );
    assert_ne!(base().request_hash(&secret("2")), reference, "the secret");

    type Change = fn(&mut JudgeSubmission);
    let changes: [(&str, Change); 21] = [
        ("judge", |r| r.judge = "other".parse().unwrap()),
        ("key", |r| {
            r.subject_key = "x".to_string().try_into().unwrap();
        }),
        ("field order", |r| r.subject.fields.reverse()),
        ("field name", |r| {
            r.subject.fields[0].name = "about".parse().unwrap();
        }),
        ("field text", |r| r.subject.fields[0].text.push(' ')),
        ("no field", |r| r.subject.fields.clear()),
        ("part order", |r| r.subject.parts.reverse()),
        ("part id", |r| r.subject.parts[0].id = "p9".parse().unwrap()),
        ("role", |r| r.subject.parts[0].role = "photo".into()),
        ("parent", |r| {
            r.subject.parts[0].parent = Some("p2".parse().unwrap());
        }),
        ("creation time", |r| {
            r.subject.parts[0].created_at = Some(0);
        }),
        ("part text", |r| {
            r.subject.parts[1].content = PartContent::Text("y".into());
        }),
        ("a source named as the text", |r| {
            r.subject.parts[1].content = PartContent::Source("x".into());
        }),
        ("attribute", |r| {
            let attributes = &mut r.subject.attributes;
            attributes.insert("followers".into(), AttributeValue::Integer(4));
        }),
        ("attribute type", |r| {
            let same_bytes = AttributeValue::Number(f64::from_bits(3));
            r.subject.attributes.insert("followers".into(), same_bytes);
        }),
        ("attribute name", |r| {
            let value = AttributeValue::Integer(3);
            r.subject.attributes = BTreeMap::from([("rate".into(), value)]);
        }),
        ("metadata", |r| r.metadata.clear()),
        ("passthrough", |r| r.passthrough.clear()),
        ("metadata as passthrough", |r| {
            std::mem::swap(&mut r.metadata, &mut r.passthrough);
        }),
        ("deadline", |r| r.deadline_seconds = Some(60)),
        ("another deadline", |r| r.deadline_seconds = Some(61)),
    ];
    let mut seen = vec![("nothing", reference)];
    for (name, change) in changes {
        let mut changed = base();
        change(&mut changed);
        let hash = hash(&changed);
        if let Some((same, _)) = seen.iter().find(|(_, other)| *other == hash) {
            panic!("`{name}` hashes as `{same}`");
        }
        seen.push((name, hash));
    }
}

#[test]
fn the_request_hash_never_changes() {
    let mut request = with_source("r", "t1");
    let attributes = &mut request.subject.attributes;
    attributes.insert("rate".into(), AttributeValue::Number(0.5));
    attributes.insert("verified".into(), AttributeValue::Boolean(true));
    attributes.insert("note".into(), AttributeValue::Text("x".into()));
    request.subject.parts[1].parent = Some("p1".parse().unwrap());
    request.subject.parts[1].created_at = Some(1_700_000_000);
    request.deadline_seconds = Some(60);
    // Stored with every judge task: another hash would turn each repeat of an
    // older request into a conflict.
    assert_eq!(
        request.request_hash(&secret("1")).as_str(),
        "ae4cd2afcf86af515ea6f39b175c115489877b6e7430aa23563689ce62a6a7e0"
    );
}

#[test]
fn debug_of_a_submission_shows_only_numbers_of_entries() {
    let request = with_source("s3cret-request", "s3cret-task");
    assert_eq!(
        format!("{request:?}"),
        "JudgeSubmission { fields: 1, parts: 2, attributes: 1, metadata: 1, passthrough: 1, .. }"
    );
}
