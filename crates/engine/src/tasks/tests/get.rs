//! Reading a task in each view.

use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_domain::MediaKind;
use apollo_domain::plan::ValueRef;
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::subject::FieldName;
use apollo_domain::task::{Progress, RunProfile, SkipReason, StepState, Task, TaskKind, TaskState};
use apollo_domain::value::Value;
use apollo_policy::testing::full_policy;
use apollo_storage::dto::{Finish, OwnerScope, Update};
use apollo_storage::store::Storage;
use apollo_storage::{Fence, StorageError};

use super::fixture::{
    NODE, finish_judge, finished, gated, idle, judgement, node, plant, plant_judge, plant_judged,
    plant_policy, plant_task, ppm, screened, stalled, tiny, until,
};
use crate::error::EngineError;
use crate::live::Live;
use crate::tasks::{TaskRead, TaskView, Tasks};
use crate::testing::config::{GATED, ORDERED};
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;

/// The tiny vit `vit` scanning a video's six frames, all of them, firing on
/// label 1 at `threshold`; the plan `scan` runs it.
fn scan_config(threshold: &str) -> String {
    format!(
        r#"
        [models.vit]
        architecture = "vit"
        path = "{{models}}/vit"
        id2label = {{ 0 = "normal", 1 = "nsfw" }}
        video_strategy = "s"
        trigger = {{ labels = [1], threshold = {threshold} }}

        [strategies.s]
        early_exit = false
        [[strategies.s.sampling]]
        step = 1
        method = "uniform"
        count = 6

        [[plans.scan.stages]]
        steps = [{{ model = "vit" }}]
        "#
    )
}

/// Runs the task `id` of the plan `plan` in `live` over `media` to its
/// finish on `scratch`, with `metadata`; returns the node's tasks.
async fn run(
    scratch: &Scratch, live: &Arc<Live>, folders: &crate::testing::live::TinyFolders, id: &str,
    plan: &str, media: (MediaKind, &[u8]), metadata: BTreeMap<String, String>,
) -> Tasks {
    let store = scratch.store();
    let mut task = Task::new(id, TaskKind::Classify, "", RunProfile::Normal, None);
    task.metadata = metadata;
    plant_task(store.as_ref(), live, folders, task, plan, None, media).await;
    let (scheduler, tasks) = node(Arc::clone(&store), Arc::clone(&store), live, folders, NODE);
    assert_eq!(scheduler.claim_pass().await.unwrap(), [id]);
    let task = finished(store.as_ref(), id).await;
    assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
    idle(&scheduler).await;
    tasks
}

async fn get(tasks: &Tasks, live: &Live, id: &str, view: TaskView) -> TaskRead {
    tasks.get(live, id, view).await.unwrap().expect("the task")
}

fn steps(task: &Task) -> Vec<&str> {
    task.results.iter().map(|r| r.step.as_str()).collect()
}

#[tokio::test]
async fn the_default_view_reads_the_results_in_plan_order_without_the_input_and_full_with_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = TinyLive::new(ORDERED).into_shared();
        let metadata = BTreeMap::from([("ref".to_string(), "42".to_string())]);
        let image = ppm(3);
        let media = (MediaKind::Image, image.as_slice());
        let tasks = run(
            scratch,
            &live,
            &folders,
            "ordered",
            "ordered",
            media,
            metadata.clone(),
        )
        .await;
        let store = scratch.store();

        let read = get(&tasks, &live, "ordered", TaskView::Default).await;
        assert_eq!(read.input, None, "{}", scratch.name());
        let task = read.task;
        assert_eq!(steps(&task), ["zeta", "alpha"], "{}", scratch.name());
        assert_eq!(task.metadata, metadata, "the metadata is echoed");
        assert_eq!(task.stopped_by, None);
        assert!(task.field_names.is_empty(), "a Classify task has no fields");
        assert_eq!(task.threshold_version, Some(0));
        let stored = store.get_task("ordered").await.unwrap().unwrap();
        assert_eq!(
            Task {
                results: Vec::new(),
                ..task.clone()
            },
            stored,
            "the task row is read as stored"
        );
        for result in &task.results {
            assert_eq!(result.state, StepState::Done, "{result:?}");
            assert_eq!(result.from, ValueRef::Input);
            assert!(matches!(result.value, Some(Value::Classification(_))));
            assert!(result.mr1.is_some() && result.content_hash.is_some());
            assert!(result.complete);
        }
        assert_eq!(task.results[0].triggered, [0, 1], "zeta fires on both");
        assert!(task.results[1].triggered.is_empty(), "alpha has no trigger");

        let full = get(&tasks, &live, "ordered", TaskView::Full).await;
        assert_eq!(full.task, task, "{}", scratch.name());
        let input = store.task_input("ordered").await.unwrap();
        assert!(input.is_some());
        assert_eq!(full.input, input, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_gated_task_reads_its_skipped_steps_and_the_step_that_stopped_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = TinyLive::new(GATED).into_shared();
        let image = ppm(5);
        let media = (MediaKind::Image, image.as_slice());
        let tasks = run(
            scratch,
            &live,
            &folders,
            "gated",
            "gated",
            media,
            BTreeMap::new(),
        )
        .await;

        let task = get(&tasks, &live, "gated", TaskView::Default).await.task;
        assert_eq!(steps(&task), ["first", "second"], "{}", scratch.name());
        assert_eq!(task.results[0].state, StepState::Done);
        let by = "first".parse().unwrap();
        assert_eq!(
            task.results[1].state,
            StepState::Skipped(SkipReason::Gated { by }),
            "{}",
            scratch.name()
        );
        assert_eq!(task.stopped_by, Some("first".parse().unwrap()));
    })
    .await;
}

#[tokio::test]
async fn current_thresholds_work_triggered_out_again_against_the_live_config() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = TinyLive::new(ORDERED).into_shared();
        let image = ppm(7);
        let media = (MediaKind::Image, image.as_slice());
        let tasks = run(
            scratch,
            &live,
            &folders,
            "now",
            "ordered",
            media,
            BTreeMap::new(),
        )
        .await;
        let given = get(&tasks, &live, "now", TaskView::Default).await.task;

        // The same thresholds give the same results.
        let same = get(&tasks, &live, "now", TaskView::CurrentThresholds).await;
        assert_eq!(same.input, None);
        assert_eq!(same.task, given, "{}", scratch.name());

        // `zeta` now fires on label 1 only, `alpha` on both, at any score.
        let reloaded = TinyLive::new(&ORDERED.replace("labels = [0, 1]", "labels = [1]").replace(
            "[models.alpha]\n",
            "[models.alpha]\n    trigger = { labels = [0, 1], threshold = 0.0 }\n",
        ));
        let now = get(&tasks, &reloaded.live, "now", TaskView::CurrentThresholds).await;
        assert_eq!(now.task.results[0].triggered, [1], "{}", scratch.name());
        assert_eq!(now.task.results[1].triggered, [0, 1], "{}", scratch.name());
        assert_eq!(now.task.threshold_version, Some(0));
        for (now, given) in now.task.results.iter().zip(&given.results) {
            assert_eq!(now.value, given.value, "the scores stay");
        }
        // The other views still read what the task finished under.
        let default = get(&tasks, &reloaded.live, "now", TaskView::Default).await;
        assert_eq!(default.task, given);
    })
    .await;
}

#[tokio::test]
async fn current_thresholds_reassemble_a_video_scan_from_its_samples() {
    if !apollo_media::testing::have_ffmpeg() {
        return;
    }
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = TinyLive::new(&scan_config("0.0")).into_shared();
        let dir = tempfile::tempdir().unwrap();
        let video = std::fs::read(apollo_media::testing::sample_video(dir.path())).unwrap();
        let media = (MediaKind::Video, video.as_slice());
        let tasks = run(
            scratch,
            &live,
            &folders,
            "clip",
            "scan",
            media,
            BTreeMap::new(),
        )
        .await;
        let given = get(&tasks, &live, "clip", TaskView::Default).await.task;
        let result = &given.results[0];
        let Some(Value::Scan(scan)) = &result.value else {
            panic!("not a scan: {result:?}");
        };
        assert_eq!(scan.samples.len(), 6, "{}", scratch.name());
        assert_eq!(result.triggered, [1]);
        assert_eq!(scan.segments.len(), 1, "every frame fires");
        assert_eq!(result.segments, scan.segments, "the scan's segments");

        // The same thresholds re-assemble the same scan.
        let same = get(&tasks, &live, "clip", TaskView::CurrentThresholds).await;
        assert_eq!(same.task, given, "{}", scratch.name());

        // A threshold no score reaches: nothing fires, the samples stay.
        let reloaded = TinyLive::new(&scan_config("1.0"));
        let now = get(&tasks, &reloaded.live, "clip", TaskView::CurrentThresholds).await;
        let result = &now.task.results[0];
        let Some(Value::Scan(now_scan)) = &result.value else {
            panic!("not a scan: {result:?}");
        };
        assert!(result.triggered.is_empty(), "{}", scratch.name());
        assert!(result.segments.is_empty() && now_scan.segments.is_empty());
        assert_eq!(now_scan.samples, scan.samples);
    })
    .await;
}

#[tokio::test]
async fn an_unknown_task_reads_as_none_and_a_deleted_one_as_its_tombstone() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = TinyLive::new(crate::testing::config::CLASSIFY).into_shared();
        let store = scratch.store();
        plant(store.as_ref(), &live, &folders, "queued", None).await;
        plant(store.as_ref(), &live, &folders, "gone", None).await;
        let (_scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );

        for view in [
            TaskView::Default,
            TaskView::Full,
            TaskView::CurrentThresholds,
        ] {
            let unknown = tasks.get(&live, "missing", view).await.unwrap();
            assert_eq!(unknown, None, "{}", scratch.name());
        }
        let queued = get(&tasks, &live, "queued", TaskView::Full).await;
        assert_eq!(queued.task.state, TaskState::Queued);
        assert!(queued.task.results.is_empty(), "nothing ran");
        assert!(queued.input.is_some());

        tasks.delete(&live, "gone").await.unwrap();
        for view in [
            TaskView::Default,
            TaskView::Full,
            TaskView::CurrentThresholds,
        ] {
            let gone = get(&tasks, &live, "gone", view).await;
            assert_eq!(gone.task.state, TaskState::Deleted, "{}", scratch.name());
            assert!(gone.task.results.is_empty());
            assert_eq!(gone.input, None, "its input is removed");
        }
    })
    .await;
}

#[tokio::test]
async fn a_judge_task_reads_its_screens_in_the_policys_order_fields_before_parts() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let revision = plant_policy(store.as_ref()).await;
        // `toxicity` stopped the part 0 before `spam`, the last screen.
        let results = [
            gated(Unit::Part(0), "spam", "toxicity"),
            screened(Unit::Part(2), "spam"),
            screened(Unit::Field(1), "spam"),
            screened(Unit::Part(2), "toxicity"),
            screened(Unit::Part(0), "toxicity"),
            screened(Unit::Field(1), "toxicity"),
            screened(Unit::Part(2), "injection"),
            screened(Unit::Part(0), "injection"),
            screened(Unit::Field(1), "injection"),
        ];
        plant_judge(store.as_ref(), "judged", &revision, &results).await;
        let (_scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );

        let task = get(&tasks, &live, "judged", TaskView::Default).await.task;
        let read: Vec<(&str, Unit)> = task
            .results
            .iter()
            .map(|result| (result.step.as_str(), result.unit))
            .collect();
        let units = [Unit::Field(1), Unit::Part(0), Unit::Part(2)];
        let expected: Vec<(&str, Unit)> = ["injection", "toxicity", "spam"]
            .into_iter()
            .flat_map(|step| units.map(|unit| (step, unit)))
            .collect();
        assert_eq!(read, expected, "{}", scratch.name());
        for result in &task.results {
            assert_eq!(result.from, ValueRef::Input);
            assert_eq!(result.model.as_str(), result.step.as_str());
            if (result.step.as_str(), result.unit) == ("spam", Unit::Part(0)) {
                let by = "toxicity".parse().unwrap();
                assert_eq!(result.state, StepState::Skipped(SkipReason::Gated { by }));
                assert_eq!(result.value, None);
            } else {
                assert_eq!(result.state, StepState::Done);
                assert!(matches!(result.value, Some(Value::Classification(_))));
            }
        }
        assert_eq!(task.stopped_by, None, "the gate stopped one part only");
        assert_eq!(task.field_names, full_policy().fields, "{}", scratch.name());

        let full = get(&tasks, &live, "judged", TaskView::Full).await;
        assert_eq!(full.task, task, "{}", scratch.name());
        assert_eq!(full.input, None, "a subject is never given back");
    })
    .await;
}

#[tokio::test]
async fn a_judge_task_without_results_reads_back_without_reading_its_revision() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        plant_judge(store.as_ref(), "queued", "not-stored", &[]).await;
        let (counted, gate) = stalled(Arc::clone(&store), false);
        let (_scheduler, tasks) = node(store, counted, &live, &folders, NODE);

        let task = get(&tasks, &live, "queued", TaskView::Default).await.task;
        assert_eq!(task.state, TaskState::Queued);
        assert!(task.results.is_empty());
        assert_eq!(gate.calls(), 2, "the task and its results");
    })
    .await;
}

#[tokio::test]
async fn a_judge_task_whose_policy_is_missing_or_unreadable_names_the_revision_and_no_content() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let wrong_type = full_policy()
            .to_json()
            .replacen("\"max_cut\":0", "\"max_cut\":\"s3cret\"", 1);
        assert!(wrong_type.contains("s3cret"));
        let unreadable = [
            ("wrong-type", wrong_type.as_str()),
            ("other-format", r#"{"format":"s3cret"}"#),
            ("no-json", "s3cret"),
            ("a-plan", r#"{"stages":[],"s3cret":1}"#),
        ];
        for (revision, stored) in unreadable {
            store
                .put_revision(revision, stored.as_bytes())
                .await
                .unwrap();
        }
        let results = [screened(Unit::Field(0), "spam")];
        let revisions = unreadable.map(|(revision, _)| revision);
        for revision in revisions.into_iter().chain(["missing"]) {
            plant_judge(store.as_ref(), revision, revision, &results).await;
        }
        let (_scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );

        for revision in revisions {
            let read = tasks.get(&live, revision, TaskView::Default).await;
            let error = read.unwrap_err();
            assert!(
                matches!(&error, EngineError::Storage(StorageError::Corrupt(problem))
                    if *problem == format!("the policy revision `{revision}` can't be read")),
                "{}: {error:?}",
                scratch.name()
            );
        }
        let read = tasks.get(&live, "missing", TaskView::Default).await;
        let error = read.unwrap_err();
        assert!(
            matches!(&error, EngineError::Precondition(problem)
                if problem == "task `missing` runs the policy revision `missing`, which is not stored"),
            "{}: {error:?}",
            scratch.name()
        );
    })
    .await;
}

/// How each view reads a completed judge with `results`, and the store calls
/// each made.
async fn judge_views(scratch: &Scratch, results: &[(Slot, Update)]) -> Vec<(TaskRead, usize)> {
    let (live, folders) = tiny("");
    let store = scratch.store();
    let revision = plant_policy(store.as_ref()).await;
    plant_judged(store.as_ref(), "judged", &revision, results).await;
    let (counted, gate) = stalled(Arc::clone(&store), false);
    let (_scheduler, tasks) = node(store, counted, &live, &folders, NODE);
    let mut reads = Vec::new();
    for view in [
        TaskView::Default,
        TaskView::CurrentThresholds,
        TaskView::Full,
    ] {
        let before = gate.calls();
        let read = get(&tasks, &live, "judged", view).await;
        reads.push((read, gate.calls() - before));
    }
    reads
}

#[tokio::test]
async fn every_view_of_a_finished_judge_has_its_judgement_and_field_names_and_no_input() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let results = [screened(Unit::Field(1), "spam")];
        for (read, calls) in judge_views(scratch, &results).await {
            let task = read.task;
            assert_eq!(task.state, TaskState::Completed, "{}", scratch.name());
            // Not `assert_eq!`: a judgement's `Debug` doesn't show what differs.
            assert!(task.judgement == Some(judgement("judged")), "{task:?}");
            assert_eq!(task.field_names, full_policy().fields);
            assert_eq!(steps(&task), ["spam"]);
            assert_eq!(read.input, None, "{}", scratch.name());
            assert_eq!(calls, 4, "the row, the results, the judgement, the policy");
        }
    })
    .await;
}

#[tokio::test]
async fn a_finished_judge_without_screens_has_its_judgement_and_no_field_names() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        for (read, calls) in judge_views(scratch, &[]).await {
            let task = read.task;
            assert!(task.judgement == Some(judgement("judged")), "{task:?}");
            assert!(task.results.is_empty());
            assert_eq!(task.field_names, Vec::<FieldName>::new());
            assert_eq!(read.input, None, "{}", scratch.name());
            assert_eq!(calls, 3, "the row, the results and the judgement");
        }
    })
    .await;
}

#[tokio::test]
async fn a_judge_that_did_not_complete_has_no_judgement_and_a_running_one_its_finished_screens() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let revision = plant_policy(store.as_ref()).await;
        let mut results = [
            screened(Unit::Field(0), "injection"),
            screened(Unit::Field(0), "toxicity"),
        ];
        results[1].1.state = StepState::Running;
        results[1].1.value = None;
        for id in ["queued", "running", "failed", "cancelled"] {
            plant_judge(store.as_ref(), id, &revision, &results).await;
        }
        let started = store
            .set_task_state("running", TaskState::Processing, Fence::Unchecked)
            .await;
        assert!(started.unwrap());
        for (id, state) in [
            ("failed", TaskState::Failed),
            ("cancelled", TaskState::Cancelled),
        ] {
            finish_judge(store.as_ref(), id, &Finish::new(state)).await;
        }
        let (_scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );

        for (id, state) in [
            ("queued", TaskState::Queued),
            ("running", TaskState::Processing),
            ("failed", TaskState::Failed),
            ("cancelled", TaskState::Cancelled),
        ] {
            let task = get(&tasks, &live, id, TaskView::Default).await.task;
            assert_eq!(task.state, state, "{}: {id}", scratch.name());
            assert!(task.judgement.is_none(), "{}: {id}", scratch.name());
            assert_eq!(steps(&task), ["injection", "toxicity"], "{id}");
            assert_eq!(task.field_names, full_policy().fields, "{id}");
            let progress = Progress::new(&task, 0);
            assert_eq!((progress.steps_done, progress.steps_total), (1, 2), "{id}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_deleted_judge_reads_as_its_bare_tombstone_also_before_its_data_is_removed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let revision = plant_policy(store.as_ref()).await;
        let results = [screened(Unit::Field(0), "spam")];
        for id in ["fenced", "deleted"] {
            plant_judged(store.as_ref(), id, &revision, &results).await;
        }
        let (_scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );
        tasks.delete(&live, "deleted").await.unwrap();
        // Every task the shared fixture plants is about this subject.
        let subject = SubjectSecret::for_try().subject_key_hash("user-1");
        let fenced = store
            .fence_subject(&subject, None, &OwnerScope::All)
            .await
            .unwrap();
        assert_eq!(fenced, ["fenced"], "{}", scratch.name());
        assert!(store.judgement("fenced").await.unwrap().is_some());

        for id in ["fenced", "deleted"] {
            for view in [
                TaskView::Default,
                TaskView::Full,
                TaskView::CurrentThresholds,
            ] {
                let read = get(&tasks, &live, id, view).await;
                assert_eq!(read.task.state, TaskState::Deleted, "{id}");
                assert!(read.task.judgement.is_none(), "{}: {id}", scratch.name());
                assert!(read.task.results.is_empty(), "{}: {id}", scratch.name());
                assert!(read.task.field_names.is_empty(), "{id}");
                assert_eq!(read.input, None, "{id}");
            }
        }
    })
    .await;
}

/// Gets the completed judge `id`, running `meanwhile` between the read of its
/// row and results and the read of its judgement.
async fn get_while(
    scratch: &Scratch, id: &str, meanwhile: impl AsyncFnOnce(&dyn Storage),
) -> Option<TaskRead> {
    let (live, folders) = tiny("");
    let store = scratch.store();
    let revision = plant_policy(store.as_ref()).await;
    let results = [screened(Unit::Field(0), "spam")];
    plant_judged(store.as_ref(), id, &revision, &results).await;
    let (held, gate) = stalled(Arc::clone(&store), false);
    let (_scheduler, tasks) = node(Arc::clone(&store), held, &live, &folders, NODE);
    gate.hold_call("judgement");
    let (read, ()) = tokio::join!(tasks.get(&live, id, TaskView::Full), async {
        assert!(until(async || gate.calls() == 3).await, "never asked");
        meanwhile(store.as_ref()).await;
        gate.release_call();
    });
    read.unwrap()
}

#[tokio::test]
async fn a_judge_deleted_while_it_is_read_is_its_tombstone_and_one_purged_is_not_found() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let deleted = get_while(scratch, "deleted", async |store: &dyn Storage| {
            store.delete_task("deleted").await.unwrap();
        })
        .await
        .expect("the tombstone");
        let tombstone = scratch.store().get_task("deleted").await.unwrap();
        assert_eq!(Some(deleted.task), tombstone, "{}", scratch.name());
        assert_eq!(deleted.input, None);

        let purged = get_while(scratch, "purged", async |store: &dyn Storage| {
            store.purge_finished_before(i64::MAX).await.unwrap();
        })
        .await;
        assert_eq!(purged, None, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn a_completed_judge_whose_judgement_is_missing_or_unreadable_is_a_corrupt_error() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (live, folders) = tiny("");
        let store = scratch.store();
        let bare = Finish::new(TaskState::Completed);
        // JSON has no NaN: it is stored as a null, which is no score.
        let mut broken = judgement("s3cret");
        broken.review[0].labels[0].score = f32::NAN;
        let broken = Finish {
            judgement: Some(broken),
            ..Finish::new(TaskState::Completed)
        };
        for (id, finish) in [("missing", bare), ("broken", broken)] {
            plant_judge(store.as_ref(), id, "policy-1", &[]).await;
            finish_judge(store.as_ref(), id, &finish).await;
        }
        let (_scheduler, tasks) = node(
            Arc::clone(&store),
            Arc::clone(&store),
            &live,
            &folders,
            NODE,
        );

        for (id, expected) in [
            (
                "missing",
                "task `missing` is completed and has no stored judgement",
            ),
            (
                "broken",
                "task `broken`: its stored judgement can't be read",
            ),
        ] {
            let error = tasks.get(&live, id, TaskView::Default).await.unwrap_err();
            assert!(
                matches!(&error, EngineError::Storage(StorageError::Corrupt(problem))
                    if problem == expected),
                "{}: {error:?}",
                scratch.name()
            );
        }
    })
    .await;
}
