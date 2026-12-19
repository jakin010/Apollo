use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Config, TriggerConfig};
use apollo_domain::Input;
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{RunProfile, Task, TaskKind};
use apollo_domain::value::{
    Aggregation, Classification, ListMatch, PerceptualHash, Prediction, Sample, Scan,
};
use apollo_inference::PdqHash;
use apollo_media::Confirm;
use apollo_storage::dto::TaskInput;
use apollo_storage::{Fence, Lease};

use super::scan_checkpoint::ScanCheckpoint;
use super::scan_seed;
use super::scan_trigger::ScanTrigger;
use super::scan_view::{ScanAssembly, ScanView};
use crate::error::EngineError;
use crate::ext::Flagging;
use crate::testing::store::Scratch;

#[test]
fn a_scan_seed_is_fixed_per_task_and_part() {
    assert_eq!(scan_seed("t-1", 0), scan_seed("t-1", 0));
    assert_ne!(scan_seed("t-1", 0), scan_seed("t-1", 1));
    assert_ne!(scan_seed("t-1", 0), scan_seed("t-2", 0));
}

#[test]
fn a_scan_seed_is_the_legacy_seed_of_the_same_task_and_index() {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(b"t-1:0");
    let legacy = u64::from_le_bytes(digest[..8].try_into().unwrap());
    assert_eq!(scan_seed("t-1", 0), legacy);
}

/// The scan trigger of model `m` under strategy `s`, with `model` added to
/// `m`'s table.
fn trigger_of(model: &str, early_exit: bool, confirm: u32) -> Option<ScanTrigger> {
    let toml = format!(
        "[models.m]\narchitecture = \"vit\"\nrepo = \"org/m\"\nvideo_strategy = \"s\"\n{model}\n\
         [strategies.s]\nearly_exit = {early_exit}\nconfirm = {confirm}\n\
         [[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n"
    );
    let config: Config = toml.parse().unwrap();
    ScanTrigger::for_scan(&config.strategies["s"], &config.models["m"])
}

#[test]
fn without_a_scan_table_the_scan_acts_on_the_trigger() {
    let t = trigger_of("trigger = { labels = [1, 2], threshold = 0.7 }", true, 0).unwrap();
    assert_eq!((t.labels.as_slice(), t.threshold), (&[1, 2][..], 0.7));
    assert!(t.stop);
    assert!(t.rule.is_none());
}

#[test]
fn a_scan_table_overrides_the_triggers_labels_and_threshold() {
    let t = trigger_of(
        "trigger = { labels = [1], threshold = 0.7 }\nscan = { labels = [3], threshold = 0.2 }",
        false,
        2,
    )
    .unwrap();
    assert_eq!((t.labels.as_slice(), t.threshold), (&[3][..], 0.2));
    assert!(!t.stop);
    assert!(t.rule.is_some());
}

#[test]
fn each_scan_key_falls_back_to_the_triggers_on_its_own() {
    let labels_only = trigger_of(
        "trigger = { labels = [1], threshold = 0.7 }\nscan = { labels = [3] }",
        true,
        0,
    )
    .unwrap();
    assert_eq!(
        (labels_only.labels.as_slice(), labels_only.threshold),
        (&[3][..], 0.7)
    );
    let threshold_only = trigger_of(
        "trigger = { labels = [1], threshold = 0.7 }\nscan = { threshold = 0.2 }",
        true,
        0,
    )
    .unwrap();
    assert_eq!(
        (threshold_only.labels.as_slice(), threshold_only.threshold),
        (&[1][..], 0.2)
    );
}

#[test]
fn a_scan_table_alone_drives_the_scan_without_a_trigger() {
    let t = trigger_of("scan = { labels = [3], threshold = 0.2 }", true, 0).unwrap();
    assert_eq!((t.labels.as_slice(), t.threshold), (&[3][..], 0.2));
}

#[test]
fn without_labels_nothing_drives_the_scan() {
    assert!(trigger_of("", true, 0).is_none());
    assert!(trigger_of("scan = { threshold = 0.2 }", true, 0).is_none());
    assert!(trigger_of("scan = { labels = [] }", true, 0).is_none());
}

// Scan::assemble.

/// A frame at `start` scoring `nsfw` on label 1 and the rest on label 0.
fn frame(index: u32, start: f64, nsfw: f32) -> Sample {
    Sample::frame(
        index,
        start,
        Classification::new(vec![
            Prediction::new(0, "sfw", 1.0 - nsfw),
            Prediction::new(1, "nsfw", nsfw),
        ]),
    )
}

fn nsfw(scan: &Scan) -> f32 {
    let p = scan.aggregated.predictions.iter().find(|p| p.label == 1);
    p.map_or(0.0, |p| p.score)
}

fn trigger(labels: &[u32], threshold: f32) -> TriggerConfig {
    TriggerConfig {
        labels: labels.to_vec(),
        threshold,
    }
}

fn view(aggregation: Aggregation, rule: Option<Confirm>, duration: f64) -> ScanView {
    ScanView {
        aggregation,
        rule,
        duration,
    }
}

const CONFIRM: Option<Confirm> = Some(Confirm {
    frames: 1,
    window: 0.25,
});

/// Frames with hashes near one another, list matches, and a frame sampled
/// later between earlier ones.
fn hashed_frames() -> Vec<Sample> {
    const A: u64 = 0x0123_4567_89ab_cdef;
    let hash = |n: u32| PerceptualHash {
        hash: PdqHash([A ^ ((1u64 << n) - 1), 1, 2, 3]).to_string(),
        quality: 90,
        at: 0.0,
    };
    let entry = |c: char, category: u32, distance: u32| ListMatch {
        hash: c.to_string().repeat(64),
        category,
        distance,
        at: 0.0,
    };
    let mut frames = vec![
        frame(0, 0.0, 0.2),
        frame(1, 1.0, 0.95),
        frame(2, 2.0, 0.9),
        frame(5, 1.5, 0.3),
        frame(3, 3.0, 0.1),
    ];
    frames[0].classification.hashes = vec![hash(0)];
    frames[1].classification.hashes = vec![hash(6)];
    frames[2].classification.hashes = vec![hash(20)];
    frames[1].classification.matches = vec![entry('a', 1, 4), entry('b', 2, 0)];
    frames[3].classification.matches = vec![entry('a', 1, 2)];
    frames
}

#[test]
fn assemble_equals_the_legacy_assembly_for_every_view_and_trigger() {
    let sets: Vec<(&str, Vec<Sample>, f64)> = vec![
        ("empty", Vec::new(), 4.0),
        ("one", vec![frame(0, 1.0, 0.9)], 2.0),
        (
            "lone spike",
            vec![
                frame(0, 2.0, 0.01),
                frame(1, 5.0, 0.9),
                frame(2, 4.75, 0.3),
                frame(3, 5.25, 0.02),
            ],
            10.0,
        ),
        (
            "two segments",
            vec![
                frame(0, 0.0, 0.1),
                frame(1, 10.0, 0.9),
                frame(2, 20.0, 0.97),
                frame(3, 30.0, 0.2),
                frame(4, 40.0, 0.88),
                frame(5, 15.0, 0.86),
            ],
            45.0,
        ),
        ("hashes and matches", hashed_frames(), 4.0),
    ];
    let triggers = [
        None,
        Some(trigger(&[1], 0.85)),
        Some(trigger(&[0, 1], 0.5)),
        Some(trigger(&[], 0.5)),
        // A label no frame carries (outside every frame's top k).
        Some(trigger(&[7], 0.01)),
    ];
    for (case, samples, duration) in &sets {
        for aggregation in [Aggregation::Max, Aggregation::Mean] {
            for rule in [None, CONFIRM] {
                for trigger in &triggers {
                    // The legacy trait is named here only, so `Scan::assemble`
                    // elsewhere is the runner's.
                    let legacy = <Scan as crate::ext::ScanExt>::assemble(
                        samples.clone(),
                        aggregation,
                        trigger
                            .as_ref()
                            .filter(|t| !t.labels.is_empty())
                            .map(|t| Flagging {
                                labels: &t.labels,
                                threshold: t.threshold,
                                rule,
                            }),
                        *duration,
                    );
                    let new = <Scan as ScanAssembly>::assemble(
                        samples.clone(),
                        &view(aggregation, rule, *duration),
                        trigger.as_ref(),
                    );
                    assert_eq!(
                        new, legacy,
                        "{case}, {aggregation:?}, {rule:?}, {trigger:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_mean_scan_with_one_frame_above_the_trigger_flags_that_frame() {
    let samples = vec![
        frame(0, 0.0, 0.1),
        frame(1, 1.0, 0.9),
        frame(2, 2.0, 0.1),
        frame(3, 3.0, 0.1),
    ];
    let scan = Scan::assemble(
        samples,
        &view(Aggregation::Mean, None, 4.0),
        Some(&trigger(&[1], 0.5)),
    );
    // The mean is below the threshold; the segment is the one frame.
    assert!(nsfw(&scan) < 0.5, "{scan:?}");
    assert_eq!(scan.segments.len(), 1, "{scan:?}");
    let segment = &scan.segments[0];
    assert_eq!((segment.start, segment.end, segment.samples), (1.0, 1.0, 1));
    assert_eq!((segment.bound_start, segment.bound_end), (0.0, 2.0));
}

#[test]
fn a_lone_spike_flags_nothing_under_a_confirmation_rule() {
    let samples = vec![
        frame(0, 2.0, 0.01),
        frame(1, 5.0, 0.9),
        frame(2, 4.75, 0.3),
        frame(3, 5.25, 0.02),
    ];
    let threshold = trigger(&[1], 0.85);
    let plain = Scan::assemble(
        samples.clone(),
        &view(Aggregation::Max, None, 10.0),
        Some(&threshold),
    );
    assert!((nsfw(&plain) - 0.9).abs() < 1e-6);
    assert_eq!(plain.segments.len(), 1);
    let confirmed = Scan::assemble(
        samples,
        &view(Aggregation::Max, CONFIRM, 10.0),
        Some(&threshold),
    );
    assert!((nsfw(&confirmed) - 0.3).abs() < 1e-6);
    assert!(confirmed.segments.is_empty());
    // The samples stay as classified, in time order.
    let order: Vec<u32> = confirmed.samples.iter().map(|s| s.index).collect();
    assert_eq!(order, [0, 2, 1, 3]);
    assert!((confirmed.samples[2].classification.predictions[1].score - 0.9).abs() < 1e-6);
}

#[test]
fn the_same_samples_flag_differently_at_another_threshold() {
    let samples = vec![frame(0, 0.0, 0.6), frame(1, 1.0, 0.8)];
    let at = |threshold: f32| {
        Scan::assemble(
            samples.clone(),
            &view(Aggregation::Max, None, 2.0),
            Some(&trigger(&[1], threshold)),
        )
        .segments
        .len()
    };
    assert_eq!((at(0.5), at(0.7), at(0.9)), (1, 1, 0));
    let none = Scan::assemble(samples, &view(Aggregation::Max, None, 2.0), None);
    assert!(none.segments.is_empty());
}

#[test]
fn a_frames_view_takes_the_strategys_aggregation_and_rule() {
    let config: Config =
        "[strategies.s]\naggregation = \"mean\"\nconfirm = 2\nconfirm_window = 0.5\n\
                          [[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 4\n"
            .parse()
            .unwrap();
    let strategy = &config.strategies["s"];
    let frames = ScanView::frames(strategy, 9.0);
    assert_eq!(frames.aggregation, Aggregation::Mean);
    assert_eq!(frames.rule, Confirm::from_strategy(strategy));
    assert!(frames.rule.is_some());
    assert_eq!(frames.duration, 9.0);
    assert_eq!(ScanView::segments(3.0), view(Aggregation::Max, None, 3.0));
}

// Checkpoints.

const TOKEN: &str = "claim-1";

/// A task `id`, stored and claimed as [`TOKEN`].
async fn claimed(scratch: &Scratch, id: &str) {
    let task = Task::new(id, TaskKind::Classify, "rev", RunProfile::Normal, None);
    let lease = Lease {
        token: TOKEN,
        node: "node-a",
        process: "p1",
        ttl: Duration::from_secs(60),
    };
    scratch
        .store()
        .create_task(
            &task,
            &TaskInput::new(Input::Text("hi".into())),
            Some(&lease),
            None,
        )
        .await
        .unwrap();
}

fn slot() -> Slot {
    Slot::Unit {
        unit: Unit::Part(0),
        step: "vit".parse().unwrap(),
    }
}

fn indices(frames: &[Sample]) -> Vec<u32> {
    frames.iter().map(|f| f.index).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_checkpoint_loads_the_frames_saved_under_its_mr1() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        claimed(scratch, "t-1").await;
        let store = scratch.store();
        let checkpoint = ScanCheckpoint::new(
            store.as_ref(),
            "t-1",
            slot(),
            Arc::from("mr1-a"),
            Fence::Claim(TOKEN),
        );
        assert!(checkpoint.load().await.unwrap().is_empty());
        checkpoint
            .save(&[frame(0, 0.0, 0.1), frame(1, 1.0, 0.2)])
            .await
            .unwrap();
        checkpoint.save(&[frame(2, 2.0, 0.3)]).await.unwrap();
        checkpoint.save(&[]).await.unwrap();
        let loaded = checkpoint.load().await.unwrap();
        assert_eq!(indices(&loaded), [0, 1, 2], "{}", scratch.name());
        assert_eq!(loaded[1], frame(1, 1.0, 0.2), "{}", scratch.name());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_checkpoint_discards_frames_saved_under_another_mr1() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        claimed(scratch, "t-1").await;
        let store = scratch.store();
        let at = |mr1: &str| {
            ScanCheckpoint::new(
                store.as_ref(),
                "t-1",
                slot(),
                Arc::from(mr1),
                Fence::Claim(TOKEN),
            )
        };
        at("old")
            .save(&[frame(0, 0.0, 0.1), frame(1, 1.0, 0.2), frame(2, 2.0, 0.3)])
            .await
            .unwrap();
        let current = at("new");
        assert!(
            current.load().await.unwrap().is_empty(),
            "{}",
            scratch.name()
        );
        // The restarted scan's frames replace the old ones by index; the
        // old frame it hasn't reached yet stays discarded.
        current
            .save(&[frame(0, 0.0, 0.5), frame(1, 1.0, 0.6)])
            .await
            .unwrap();
        let loaded = current.load().await.unwrap();
        assert_eq!(indices(&loaded), [0, 1], "{}", scratch.name());
        assert_eq!(loaded[0], frame(0, 0.0, 0.5), "{}", scratch.name());
        assert_eq!(indices(&at("old").load().await.unwrap()), [2]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_checkpoint_the_fence_refuses_stops_the_scan_and_writes_nothing() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        claimed(scratch, "t-1").await;
        let store = scratch.store();
        let stale = ScanCheckpoint::new(
            store.as_ref(),
            "t-1",
            slot(),
            Arc::from("mr1-a"),
            Fence::Claim("claim-0"),
        );
        assert!(matches!(
            stale.save(&[frame(0, 0.0, 0.1)]).await,
            Err(EngineError::Cancelled)
        ));
        let gone = ScanCheckpoint::new(
            store.as_ref(),
            "t-gone",
            slot(),
            Arc::from("mr1-a"),
            Fence::Claim(TOKEN),
        );
        assert!(matches!(
            gone.save(&[frame(0, 0.0, 0.1)]).await,
            Err(EngineError::Cancelled)
        ));
        let held = ScanCheckpoint::new(
            store.as_ref(),
            "t-1",
            slot(),
            Arc::from("mr1-a"),
            Fence::Claim(TOKEN),
        );
        assert!(held.load().await.unwrap().is_empty(), "{}", scratch.name());
    })
    .await;
}
