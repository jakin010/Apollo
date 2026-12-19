//! Reading a task in each view.

use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_domain::MediaKind;
use apollo_domain::plan::ValueRef;
use apollo_domain::task::{RunProfile, SkipReason, StepState, Task, TaskKind, TaskState};
use apollo_domain::value::Value;

use super::fixture::{NODE, finished, idle, node, plant, plant_task, ppm};
use crate::live::Live;
use crate::tasks::{TaskRead, TaskView, Tasks};
use crate::testing::config::GATED;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;

/// The tiny vits `zeta` and `alpha` in the plan `ordered`, `zeta` first:
/// the plan's order is not its steps' names' order. `zeta` fires on both
/// labels at any score.
const ORDERED: &str = r#"
    [models.zeta]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    trigger = { labels = [0, 1], threshold = 0.0 }
    [models.alpha]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.ordered.stages]]
    steps = [{ model = "zeta" }]
    [[plans.ordered.stages]]
    steps = [{ model = "alpha" }]
"#;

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
