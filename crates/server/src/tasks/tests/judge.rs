//! `Judge`: from its request to the judgement every read shows, and each
//! refusal with its code.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::task::TaskState;
use apollo_engine::EventKind;
use apollo_engine::testing::recorder::Recorder;
use apollo_proto::part::Content;
use apollo_proto::tasks_server::Tasks;
use apollo_proto::{
    self as pb, AttributeValue, DeleteTaskRequest, GetTaskRequest, JudgeRequest, ListTasksRequest,
    Part, SubjectField, Task, TaskView, WatchTaskRequest, attribute_value, unit, unit_ref,
    watch_event,
};
use tonic::{Code, Request, Status};

use super::node::{Database, Node, POLICY, secret};
use crate::convert::task_event_to_proto;
use crate::ext::OVERLOADED_HEADER;
use crate::testing::{as_caller, classify_bytes, ppm, serve_tasks};

/// In every text, role or key of a caller that no reply or error may show.
const MARKER: &str = "s3cret";

fn field(name: &str, text: &str) -> SubjectField {
    SubjectField {
        name: name.into(),
        text: text.into(),
    }
}

fn part(id: &str, role: &str, content: Content) -> Part {
    Part {
        id: id.into(),
        role: role.into(),
        content: Some(content),
        ..Default::default()
    }
}

fn post(id: &str, text: &str) -> Part {
    part(id, "post", Content::Text(text.into()))
}

fn photo(id: &str, source: &str) -> Part {
    part(id, "photo", Content::TaskRef(source.into()))
}

/// A Judge by `profiles` of a bio and `parts`.
pub(super) fn judge_of(request_id: &str, parts: Vec<Part>) -> JudgeRequest {
    JudgeRequest {
        judge: "profiles".into(),
        subject_key: MARKER.into(),
        fields: vec![field("bio", "a s3cret bio")],
        parts,
        request_id: request_id.into(),
        ..Default::default()
    }
}

/// A Judge by `profiles` of a bio and the photo `source`.
pub(super) fn judge_photo(request_id: &str, source: &str) -> JudgeRequest {
    judge_of(request_id, vec![photo("p1", source)])
}

fn attribute(request: &mut JudgeRequest, name: &str, value: attribute_value::Value) {
    let value = AttributeValue { value: Some(value) };
    request.attributes.insert(name.into(), value);
}

/// The id of a finished Classify of `source` by `model` from `subject`.
async fn classified(
    node: &Node, subject: Option<&str>, model: &str, source: Option<pb::Source>,
) -> String {
    let mut request = classify_bytes(&[model], "", &ppm());
    request.source = source.or(request.source);
    request.wait_seconds = 60;
    let task = node.svc.classify(as_caller(request, subject, false)).await;
    let task = task.unwrap().into_inner();
    assert_eq!(task.state(), pb::TaskState::Completed, "{task:?}");
    task.id
}

/// The id of a finished Classify of an image from `subject`.
pub(super) async fn classified_photo(node: &Node, subject: Option<&str>) -> String {
    classified(node, subject, "nsfw", None).await
}

/// The refusal of `request` from anyone, which shows nothing of the subject.
async fn refused(node: &Node, request: JudgeRequest) -> Status {
    let reply = node.svc.judge(Request::new(request)).await;
    let status = reply.expect_err("a refusal");
    assert!(!status.message().contains(MARKER), "{status:?}");
    status
}

async fn listed(node: &Node) -> Vec<Task> {
    let page = node.svc.list(Request::new(ListTasksRequest::default()));
    page.await.unwrap().into_inner().tasks
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_over_grpc_shows_one_judgement_in_its_reply_get_list_watch_and_webhook() {
    Database::on_every_backend(async |db: &Database| {
        let sink = Arc::new(Recorder::default());
        let node = db.judging_to(sink.clone());
        let source = classified_photo(&node, None).await;
        let (mut client, stop) = serve_tasks(&node.engine).await;

        let passthrough = BTreeMap::from([("s3cret pass".to_string(), MARKER.to_string())]);
        let metadata = BTreeMap::from([("ref".to_string(), "42".to_string())]);
        let attribute = |value| AttributeValue { value: Some(value) };
        let request = JudgeRequest {
            fields: vec![field("bio", "a s3cret bio"), field("name", " ")],
            attributes: BTreeMap::from([
                (
                    "followers".to_string(),
                    attribute(attribute_value::Value::Integer(9_876_543)),
                ),
                (
                    "verified".to_string(),
                    attribute(attribute_value::Value::Boolean(true)),
                ),
            ]),
            metadata: metadata.clone(),
            passthrough: passthrough.clone(),
            wait_seconds: 60,
            ..judge_of(
                "r",
                vec![
                    post("t1", "a s3cret post"),
                    Part {
                        parent_id: "t1".into(),
                        created_at: Some(pb::Timestamp {
                            seconds: 100,
                            nanos: 0,
                        }),
                        ..photo("p1", &source)
                    },
                    post("t2", "another s3cret post"),
                ],
            )
        };
        let reply = client.judge(request).await.unwrap().into_inner();

        assert_eq!(reply.state(), pb::TaskState::Completed, "{}", db.name);
        assert_eq!(reply.kind(), pb::TaskKind::Judge);
        assert_eq!(reply.class(), pb::WorkClass::Bulk);
        assert_eq!(reply.judge, "profiles");
        assert_eq!(reply.request_id, "r");
        assert_eq!(reply.metadata, metadata);
        assert!(reply.deadline_at.is_some());
        assert_eq!(reply.results, []);
        let judgement = reply.judgement.clone().expect("a judgement");
        assert_eq!(judgement.policy_revision, reply.revision);
        assert_eq!(judgement.tier, "review");
        let labels: Vec<(&str, bool)> = judgement.sets[0]
            .labels
            .iter()
            .map(|label| (label.id.as_str(), label.triggered))
            .collect();
        assert_eq!(labels, [("nudity", true), ("harassment", true)]);
        let evidence = judgement.sets[0].labels[0].evidence.as_ref().unwrap();
        assert_eq!(
            evidence.unit.as_ref().unwrap().kind,
            Some(unit_ref::Kind::PartId("p1".into()))
        );
        assert_eq!(judgement.review.len(), 5);
        let coverage = judgement.coverage.as_ref().unwrap();
        assert_eq!(
            (coverage.total, coverage.read, coverage.empty),
            (5, 4, 1),
            "{}",
            db.name
        );
        assert_eq!(coverage.unread, []);

        let mut replies = vec![reply.clone()];
        for view in [TaskView::Default, TaskView::CurrentThresholds] {
            let task_id = reply.id.clone();
            let request = GetTaskRequest {
                task_id,
                view: view as i32,
            };
            let got = client.get(request).await.unwrap().into_inner();
            assert_eq!(got, reply, "{}: {view:?}", db.name);
            replies.push(got);
        }
        let list = client.list(ListTasksRequest::default()).await.unwrap();
        let tasks = list.into_inner().tasks;
        let listed = tasks.into_iter().find(|task| task.id == reply.id);
        assert_eq!(listed.as_ref(), Some(&reply), "{}", db.name);
        replies.extend(listed);
        let request = WatchTaskRequest {
            task_id: reply.id.clone(),
            view: 0,
        };
        let mut events = client.watch(request).await.unwrap().into_inner();
        let mut last = None;
        while let Some(event) = events.message().await.unwrap() {
            last = event.event;
        }
        let Some(watch_event::Event::Task(watched)) = last else {
            panic!("{}: the watch ends without the task", db.name);
        };
        assert_eq!(watched, reply, "{}", db.name);
        replies.push(watched);
        for _ in 0..1000 {
            if !sink.finished(&reply.id).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut sent = sink.events();
        sent.retain(|e| e.kind == EventKind::Finished && e.task.id == reply.id);
        assert_eq!(sent.len(), 1, "{}: {sent:?}", db.name);
        let sent = task_event_to_proto(&sent[0], 1);
        assert_eq!(sent.task.as_ref(), Some(&reply), "{}", db.name);
        assert!(sent.passthrough == passthrough, "{}", db.name);
        replies.extend(sent.task);

        let request = GetTaskRequest {
            task_id: reply.id.clone(),
            view: TaskView::Full as i32,
        };
        let full = client.get(request).await.unwrap().into_inner();
        let units: Vec<_> = full
            .results
            .iter()
            .map(|result| {
                assert_eq!((result.step.as_str(), &*result.model), ("toxic", "toxic"));
                assert_eq!(result.state(), pb::StepState::Done);
                let output = result.value.as_ref().unwrap().output.as_ref();
                assert!(matches!(output, Some(pb::value::Output::Classification(_))));
                result.unit.clone().unwrap().kind.unwrap()
            })
            .collect();
        assert_eq!(units.len(), 3, "{}: {units:?}", db.name);
        for unit in [
            unit::Kind::Field("bio".into()),
            unit::Kind::Part(0),
            unit::Kind::Part(2),
        ] {
            assert!(units.contains(&unit), "{}: {units:?}", db.name);
        }
        assert_eq!(full.progress, reply.progress);
        assert_eq!(full.progress.as_ref().unwrap().steps_total, 3);
        replies.push(full.clone());
        assert_eq!(
            Task {
                results: Vec::new(),
                ..full
            },
            reply
        );
        for reply in replies {
            let shown = format!("{reply:?}");
            assert!(!shown.contains(MARKER), "{}: {shown}", db.name);
            assert!(!shown.contains("9876543"), "{}: {shown}", db.name);
        }

        drop(client);
        stop.send(()).unwrap();
        node.idle().await;
    })
    .await;
}

/// Small limits on the subject.
fn limited(config: &mut Config) {
    let limits =
        "[limits]\nmax_subject_parts = 3\nmax_text = \"64b\"\nmax_subject_bytes = \"150b\"";
    config.limits = limits.parse::<Config>().unwrap().limits;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_the_shape_the_policy_or_a_limit_refuses_names_the_field_and_makes_no_task() {
    type Change = fn(&mut JudgeRequest);
    let cases: &[(&str, Change)] = &[
        // The shape.
        ("`judge`", |r| r.judge = "s3cret judge".into()),
        ("`subject_key`", |r| r.subject_key.clear()),
        ("`subject_key`", |r| r.subject_key = MARKER.repeat(43)),
        ("fields[0].name", |r| {
            r.fields[0].name = "s3cret name".into();
        }),
        ("parts[1].id", |r| r.parts[1].id.clear()),
        ("parts[1].id", |r| r.parts[1].id = "x".repeat(129)),
        ("parts[1].id", |r| r.parts[1].id = "a\u{7}".into()),
        ("parts[1] has no `text` or `task_ref`", |r| {
            r.parts[1].content = None;
        }),
        ("parts[1].task_ref", |r| {
            r.parts[1].content = Some(Content::TaskRef(String::new()));
        }),
        ("`attributes[0]`", |r| {
            let none = AttributeValue { value: None };
            r.attributes.insert(MARKER.into(), none);
        }),
        ("`attributes[0]`", |r| {
            attribute(r, MARKER, attribute_value::Value::Number(f64::NAN));
        }),
        ("`metadata[0]`", |r| {
            r.metadata.insert(MARKER.repeat(11), String::new());
        }),
        ("`metadata[0]`", |r| {
            r.metadata.insert(MARKER.into(), "v".repeat(513));
        }),
        ("`passthrough[0]`", |r| {
            r.passthrough.insert(MARKER.into(), "v".repeat(513));
        }),
        ("`request_id`", |r| r.request_id = "r".repeat(129)),
        ("`wait_seconds`", |r| r.wait_seconds = 301),
        // The policy.
        ("fields[1] is not a field", |r| {
            r.fields.push(field(MARKER, "x"));
        }),
        ("fields[1] has the same name as fields[0]", |r| {
            r.fields.push(field("bio", "x"));
        }),
        ("parts[1].role", |r| r.parts[1].role = MARKER.into()),
        ("parts[1].role", |r| r.parts[1].role.clear()),
        ("parts[1] has the same id as parts[0]", |r| {
            r.parts[1].id = "t1".into();
        }),
        ("parts[2] has the same task_ref as parts[1]", |r| {
            r.parts.remove(1);
            r.parts.extend([photo("p1", MARKER), photo("p2", MARKER)]);
        }),
        ("parts[1].parent_id names no part", |r| {
            r.parts[1].parent_id = MARKER.into();
        }),
        ("parts[1].parent_id names no part", |r| {
            r.parts[1].parent_id = "s3cret\n".into();
        }),
        ("parts[0].parent_id makes the part its own ancestor", |r| {
            r.parts[0].parent_id = "t2".into();
            r.parts[1].parent_id = "t1".into();
        }),
        ("`attributes` has a key", |r| {
            attribute(r, MARKER, attribute_value::Value::Boolean(true));
        }),
        ("attribute `followers` must be an integer", |r| {
            attribute(r, "followers", attribute_value::Value::Text(MARKER.into()));
        }),
        ("nothing to judge", |r| {
            r.fields.clear();
            r.parts.clear();
            attribute(r, "followers", attribute_value::Value::Integer(1));
        }),
        ("nothing to judge", |r| {
            r.fields[0].text = " \n".into();
            r.parts = vec![post("t1", "")];
        }),
        ("`deadline_seconds`", |r| r.deadline_seconds = u32::MAX),
        // The limits.
        ("[limits].max_subject_parts", |r| {
            r.parts.extend([post("t3", "x"), post("t4", "x")]);
        }),
        ("the text of fields[0]", |r| {
            r.fields[0].text = MARKER.repeat(11);
        }),
        ("the text of parts[1] (`t2`)", |r| {
            r.parts[1] = post("t2", &MARKER.repeat(11));
        }),
        ("[limits].max_subject_bytes", |r| {
            r.fields[0].text = "x".repeat(60);
            r.parts = vec![post("t1", &"x".repeat(60)), post("t2", &"x".repeat(60))];
        }),
    ];
    Database::on_every_backend(async |db: &Database| {
        let node = db.judging_with(secret("1"), limited);
        let request = || judge_of("r", vec![post("t1", "a s3cret post"), post("t2", "")]);
        for (names, change) in cases {
            let mut request = request();
            change(&mut request);
            let status = refused(&node, request).await;
            let case = format!("{}: {names}: {status:?}", db.name);
            assert_eq!(status.code(), Code::InvalidArgument, "{case}");
            assert!(status.message().contains(names), "{case}");
        }
        assert_eq!(listed(&node).await, [], "{}", db.name);
        // What each case changed is a request the judge takes.
        node.svc.judge(Request::new(request())).await.unwrap();
        node.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_bio_with_a_photo_under_an_empty_post_is_judged() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.judging();
        let source = classified_photo(&node, None).await;
        let child = Part {
            parent_id: "t1".into(),
            ..photo("p1", &source)
        };
        let mut request = judge_of("", vec![post("t1", ""), child]);
        request.fields[0].text.clear();
        request.wait_seconds = 60;
        let task = node.svc.judge(Request::new(request)).await.unwrap();
        let task = task.into_inner();
        assert_eq!(task.state(), pb::TaskState::Completed, "{}", db.name);
        let coverage = task.judgement.unwrap().coverage.unwrap();
        assert_eq!((coverage.total, coverage.read, coverage.empty), (3, 1, 2));
        node.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_the_judge_cant_use_is_refused_with_its_code_and_makes_no_task() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.judging();
        let text = pb::Source {
            kind: pb::MediaKind::Text as i32,
            content: Some(pb::source::Content::Text("hello".into())),
            ..Default::default()
        };
        let text = classified(&node, None, "toxic", Some(text)).await;
        node.plant("running", None, TaskState::Processing, &[], Vec::new())
            .await;
        // A video; the policy names no results for one.
        node.plant_done("video", None).await;
        let judged = node
            .svc
            .judge(Request::new(judge_of("judged", Vec::new())))
            .await;
        let judged = judged.unwrap().into_inner().id;
        let before = listed(&node).await.len();

        for (source, code, problem) in [
            (text.as_str(), Code::InvalidArgument, "classified a text"),
            ("video", Code::InvalidArgument, "of kind `video`"),
            (&judged, Code::InvalidArgument, "a Judge task"),
            ("nowhere", Code::NotFound, "task not found"),
            ("running", Code::FailedPrecondition, "hasn't ended yet"),
        ] {
            let status = refused(&node, judge_photo("r", source)).await;
            let case = format!("{}: {problem}: {status:?}", db.name);
            assert_eq!(status.code(), code, "{case}");
            assert!(status.message().starts_with("parts[0] (`p1`): "), "{case}");
            assert!(status.message().contains(problem), "{case}");
        }
        assert_eq!(listed(&node).await.len(), before, "{}", db.name);
        node.idle().await;
    })
    .await;
}

/// [`POLICY`] whose images also need a result of the model `other`.
fn needs(config: &mut Config, other: &str) {
    let image = "[screens.image]\n    require = [{ model = \"nsfw\" }]";
    assert!(POLICY.contains(image));
    let policy = POLICY.replace(
        image,
        &format!(
            "[screens.image]\n    require = [{{ model = \"nsfw\" }}, {{ model = \"{other}\" }}]"
        ),
    );
    let judge = config.judges.get_mut("profiles").unwrap();
    judge.set_policy_text(policy);
}

fn add_models(config: &mut Config, toml: &str) {
    config.models.extend(toml.parse::<Config>().unwrap().models);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_without_a_result_the_policy_insists_on_is_a_failed_precondition() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.judging_with(secret("1"), |config| {
            let nsfw = config.models["nsfw"].clone();
            config.models.insert("scene".into(), nsfw);
            needs(config, "scene");
        });
        let source = classified_photo(&node, None).await;
        let status = refused(&node, judge_photo("r", &source)).await;
        assert_eq!(status.code(), Code::FailedPrecondition, "{status:?}");
        assert_eq!(
            status.message(),
            "parts[0] (`p1`): model `scene` is missing; 1 result of 1 part can't be used"
        );
        assert_eq!(listed(&node).await.len(), 1, "{}", db.name);
        node.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_id_that_cant_be_used_again_is_a_failed_precondition() {
    Database::on_every_backend(async |db: &Database| {
        let node = db.judging();
        let judge = async |node: &Node, request| {
            let reply = node.svc.judge(Request::new(request)).await;
            reply.unwrap().into_inner().id
        };
        let first = judge(&node, judge_of("r", Vec::new())).await;
        assert_eq!(judge(&node, judge_of("r", Vec::new())).await, first);
        let deleted = judge(&node, judge_of("deleted", Vec::new())).await;
        let delete = DeleteTaskRequest { task_id: deleted };
        node.svc.delete(Request::new(delete)).await.unwrap();

        let precondition = async |node: &Node, request, message: &str| {
            let status = refused(node, request).await;
            assert_eq!(status.code(), Code::FailedPrecondition, "{status:?}");
            assert!(status.message().contains(message), "{status:?}");
        };
        let other = judge_of("r", vec![post("t1", "x")]);
        precondition(&node, other, "belongs to a judge task with other content").await;
        let again = judge_of("deleted", Vec::new());
        precondition(&node, again, "was deleted; use a new request_id").await;
        let mut unknown = judge_of("", Vec::new());
        unknown.judge = "nobody".into();
        precondition(&node, unknown, "judge `nobody` is not configured").await;

        // An instance under another secret than the database accepts, then one
        // under the secret it was changed to.
        let changed = db.judging_with(secret("2"), |_| {});
        let status = refused(&changed, judge_of("", Vec::new())).await;
        assert_eq!(status.code(), Code::Unavailable, "{}", db.name);
        assert!(status.message().contains("subject secret"), "{status:?}");
        let accepted = secret("2");
        let accept = node.store.replace_secret_id(accepted.id(), "test");
        accept.await.unwrap();
        let again = judge_of("r", Vec::new());
        precondition(&changed, again, "the server's subject secret changed").await;

        assert_eq!(listed(&node).await.len(), 1, "{}", db.name);
        node.idle().await;
        changed.idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_that_cant_take_work_for_now_is_unavailable_or_overloaded() {
    type Change = fn(&mut Config);
    let cases: [(&str, Change, Code, Option<&str>); 4] = [
        (
            "waits for the labels of `nsfw`",
            |config| {
                let nsfw = config.models.get_mut("nsfw").unwrap();
                nsfw.path = None;
                nsfw.id2label = None;
                nsfw.repo = "test/nsfw".into();
            },
            Code::Unavailable,
            None,
        ),
        (
            "blocklist `abuse` isn't loaded",
            |config| {
                add_models(
                    config,
                    "[models.known]\narchitecture = \"pdq\"\nhash_source = \"database\"\n\
                     list = \"abuse\"\nemit_hashes = true\ncategories = { 1 = \"abuse\" }\n",
                );
                needs(config, "known");
            },
            Code::Unavailable,
            None,
        ),
        (
            "judge `profiles` is full",
            // Full without a task, which no config file can ask for.
            |config| config.judges.get_mut("profiles").unwrap().max_queued = 0,
            Code::ResourceExhausted,
            Some("judge"),
        ),
        (
            "memory",
            // Any process is over it.
            |config| config.app.max_memory = "1kb".into(),
            Code::ResourceExhausted,
            Some("memory"),
        ),
    ];
    Database::on_every_backend(async |db: &Database| {
        for (message, change, code, overload) in &cases {
            let node = db.judging_with(secret("1"), change);
            let status = refused(&node, judge_of("r", Vec::new())).await;
            let case = format!("{}: {message}: {status:?}", db.name);
            assert_eq!(status.code(), *code, "{case}");
            assert!(status.message().contains(message), "{case}");
            let header = status.metadata().get(OVERLOADED_HEADER);
            let header = header.map(|value| value.to_str().unwrap());
            assert_eq!(header, *overload, "{case}");
            assert_eq!(listed(&node).await, [], "{case}");
            node.idle().await;
        }
    })
    .await;
}
