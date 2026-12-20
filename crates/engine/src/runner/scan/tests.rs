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
use crate::testing::store::Scratch;

#[test]
fn a_scan_seed_is_fixed_per_task_and_part() {
    assert_eq!(scan_seed("t-1", 0), scan_seed("t-1", 0));
    assert_ne!(scan_seed("t-1", 0), scan_seed("t-1", 1));
    assert_ne!(scan_seed("t-1", 0), scan_seed("t-2", 0));
}

#[test]
fn a_scan_seed_is_the_sha256_of_the_task_and_part_index() {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(b"t-1:0");
    let seed = u64::from_le_bytes(digest[..8].try_into().unwrap());
    assert_eq!(scan_seed("t-1", 0), seed);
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

#[test]
fn flagged_samples_merge_into_segments_bounded_by_clear_ones() {
    let samples = vec![
        frame(0, 0.0, 0.1),
        frame(1, 10.0, 0.9),
        frame(2, 20.0, 0.97),
        frame(3, 30.0, 0.2),
        frame(4, 40.0, 0.88),
        // Sampled later (refine), but in time between 1 and 2: still one
        // segment, since it is flagged too.
        frame(5, 15.0, 0.86),
    ];
    let scan = Scan::assemble(
        samples,
        &view(Aggregation::Max, None, 45.0),
        Some(&trigger(&[1], 0.85)),
    );
    assert_eq!(scan.segments.len(), 2);

    let first = &scan.segments[0];
    assert_eq!((first.label, first.name.as_str()), (1, "nsfw"));
    assert_eq!((first.start, first.end), (10.0, 20.0));
    assert_eq!((first.bound_start, first.bound_end), (0.0, 30.0));
    assert_eq!(first.samples, 3);
    assert!((first.peak - 0.97).abs() < 1e-6);
    assert_eq!(first.peak_at, 20.0);

    // The last one runs to the end of the media.
    let last = &scan.segments[1];
    assert_eq!((last.start, last.end), (40.0, 40.0));
    assert_eq!((last.bound_start, last.bound_end), (30.0, 45.0));
    assert_eq!(last.samples, 1);
    assert!((last.peak - 0.88).abs() < 1e-6);
    assert_eq!(last.peak_at, 40.0);
}

#[test]
fn a_clear_sample_splits_a_segment() {
    let samples = vec![frame(0, 1.0, 0.9), frame(1, 2.0, 0.5), frame(2, 3.0, 0.9)];
    let scan = Scan::assemble(
        samples,
        &view(Aggregation::Max, None, 4.0),
        Some(&trigger(&[1], 0.85)),
    );
    let spans: Vec<_> = scan
        .segments
        .iter()
        .map(|s| (s.bound_start, s.start, s.end, s.bound_end))
        .collect();
    assert_eq!(spans, [(0.0, 1.0, 1.0, 2.0), (2.0, 3.0, 3.0, 4.0)]);
}

#[test]
fn each_trigger_label_gets_its_own_segments_ordered_by_start_then_label() {
    let samples = vec![frame(0, 0.0, 0.9), frame(1, 1.0, 0.2), frame(2, 2.0, 0.6)];
    let scan = Scan::assemble(
        samples,
        &view(Aggregation::Max, None, 3.0),
        Some(&trigger(&[0, 1], 0.5)),
    );
    let spans: Vec<_> = scan
        .segments
        .iter()
        .map(|s| (s.label, s.start, s.end, s.samples))
        .collect();
    // Label 0 (sfw = 1 - nsfw) only on the middle frame.
    assert_eq!(
        spans,
        [(1, 0.0, 0.0, 1), (0, 1.0, 1.0, 1), (1, 2.0, 2.0, 1)]
    );
}

#[test]
fn a_trigger_without_labels_or_on_a_label_no_frame_carries_flags_nothing() {
    let samples = vec![frame(0, 0.0, 0.99), frame(1, 1.0, 0.98)];
    for (case, trigger) in [
        ("no labels", trigger(&[], 0.01)),
        ("label outside the top k", trigger(&[7], 0.01)),
    ] {
        for rule in [None, CONFIRM] {
            let scan = Scan::assemble(
                samples.clone(),
                &view(Aggregation::Max, rule, 2.0),
                Some(&trigger),
            );
            assert!(scan.segments.is_empty(), "{case}, {rule:?}");
            // Nothing to confirm: the scores stay as classified.
            assert!((nsfw(&scan) - 0.99).abs() < 1e-6, "{case}, {rule:?}");
        }
    }
}

#[test]
fn an_empty_scan_has_no_scores_segments_hashes_or_matches() {
    let scan = Scan::assemble(
        Vec::new(),
        &view(Aggregation::Mean, CONFIRM, 4.0),
        Some(&trigger(&[1], 0.5)),
    );
    assert!(scan.samples.is_empty());
    assert!(scan.segments.is_empty());
    assert!(scan.aggregated.predictions.is_empty());
    assert!(scan.aggregated.hashes.is_empty());
    assert!(scan.aggregated.matches.is_empty());
}

const A: u64 = 0x0123_4567_89ab_cdef;

/// The hex of `base` with its low `flipped` bits flipped.
fn hex(base: u64, flipped: u32) -> String {
    PdqHash([base ^ ((1u64 << flipped) - 1), 1, 2, 3]).to_string()
}

/// A frame at `start` whose hash is `base` with its low `flipped` bits
/// flipped; `None` is a frame without a hash (low quality).
fn hashed(index: u32, start: f64, base: u64, flipped: Option<u32>) -> Sample {
    let mut c = Classification::default();
    if let Some(n) = flipped {
        c.hashes.push(PerceptualHash {
            hash: hex(base, n),
            quality: 90,
            at: 0.0,
        });
    }
    Sample::frame(index, start, c)
}

fn kept(scan: &Scan) -> Vec<(f64, String)> {
    scan.aggregated
        .hashes
        .iter()
        .map(|h| (h.at, h.hash.clone()))
        .collect()
}

#[test]
fn a_scan_keeps_each_distinct_hash_once() {
    let samples = vec![
        hashed(0, 0.0, A, Some(0)),
        // Sampled later, in time after the blank frame.
        hashed(5, 3.0, A, Some(12)),
        hashed(1, 1.0, A, Some(6)),
        hashed(2, 2.0, A, None),
        hashed(3, 4.0, !A, Some(0)),
        hashed(4, 5.0, A, Some(0)),
    ];
    let out = Scan::assemble(samples, &view(Aggregation::Max, None, 6.0), None);
    assert_eq!(
        kept(&out),
        [
            (0.0, hex(A, 0)),
            // 6 bits from the first: the same shot. 12 bits from the first:
            // kept, though only 6 from the frame before, which was left out.
            (3.0, hex(A, 12)),
            (4.0, hex(!A, 0)),
            // The first shot again, after another one.
            (5.0, hex(A, 0)),
        ]
    );
    // The samples keep their own hashes, at 0.
    assert_eq!(out.samples[1].classification.hashes.len(), 1);
    assert_eq!(out.samples[1].classification.hashes[0].at, 0.0);
    // Without hashes, none.
    let plain = Scan::assemble(
        vec![frame(0, 1.0, 0.5)],
        &view(Aggregation::Max, None, 2.0),
        None,
    );
    assert!(plain.aggregated.hashes.is_empty());
}

#[test]
fn a_blank_frame_between_two_copies_of_a_shot_does_not_repeat_it() {
    let blank = vec![
        hashed(0, 0.0, A, Some(0)),
        hashed(1, 1.0, A, None),
        hashed(2, 2.0, A, Some(3)),
    ];
    let out = Scan::assemble(blank, &view(Aggregation::Max, None, 3.0), None);
    assert_eq!(kept(&out), [(0.0, hex(A, 0))]);
}

#[test]
fn a_hash_eight_bits_from_the_last_kept_is_a_repeat_and_nine_is_not() {
    let at = |flipped: u32| {
        let samples = vec![hashed(0, 0.0, A, Some(0)), hashed(1, 1.0, A, Some(flipped))];
        kept(&Scan::assemble(
            samples,
            &view(Aggregation::Max, None, 2.0),
            None,
        ))
        .len()
    };
    assert_eq!((at(8), at(9)), (1, 2));
}

#[test]
fn a_hash_that_does_not_parse_is_kept_and_never_compared() {
    let mut odd = Sample::frame(1, 1.0, Classification::default());
    odd.classification.hashes.push(PerceptualHash {
        hash: "not a hash".into(),
        quality: 90,
        at: 0.0,
    });
    let samples = vec![
        hashed(0, 0.0, A, Some(0)),
        odd,
        // Compared with the hash before the one that did not parse.
        hashed(2, 2.0, A, Some(3)),
        hashed(3, 3.0, !A, Some(0)),
    ];
    let out = Scan::assemble(samples, &view(Aggregation::Max, None, 4.0), None);
    assert_eq!(
        kept(&out),
        [
            (0.0, hex(A, 0)),
            (1.0, "not a hash".to_string()),
            (3.0, hex(!A, 0)),
        ]
    );
}

fn entry(hash: char, category: u32, distance: u32) -> ListMatch {
    ListMatch {
        hash: hash.to_string().repeat(64),
        category,
        distance,
        at: 0.0,
    }
}

#[test]
fn a_scan_reports_each_matched_entry_once_with_its_closest_frame() {
    let matched = |index: u32, start: f64, matches: Vec<ListMatch>| {
        Sample::frame(
            index,
            start,
            Classification {
                matches,
                ..Classification::default()
            },
        )
    };
    let samples = vec![
        // Sampled later, in time before the others.
        matched(3, 0.5, vec![entry('b', 1, 9)]),
        matched(0, 1.0, vec![entry('a', 1, 4), entry('c', 2, 0)]),
        matched(1, 2.0, vec![entry('a', 1, 2)]),
        matched(2, 3.0, vec![entry('a', 1, 2), entry('b', 1, 1)]),
        matched(4, 4.0, Vec::new()),
    ];
    let out = Scan::assemble(samples, &view(Aggregation::Max, None, 5.0), None);
    let got: Vec<(char, u32, u32, f64)> = out
        .aggregated
        .matches
        .iter()
        .map(|m| (m.hash.chars().next().unwrap(), m.category, m.distance, m.at))
        .collect();
    // By category, then distance; each entry at the first frame that came
    // closest to it.
    assert_eq!(got, [('b', 1, 1, 3.0), ('a', 1, 2, 2.0), ('c', 2, 0, 1.0)]);
    // The frames keep their own, at 0.
    assert_eq!(
        out.samples[1].classification.matches,
        [entry('a', 1, 4), entry('c', 2, 0)]
    );
    // Without matches, none.
    let plain = Scan::assemble(
        vec![frame(0, 1.0, 0.5)],
        &view(Aggregation::Max, None, 2.0),
        None,
    );
    assert!(plain.aggregated.matches.is_empty());
}

#[test]
fn matches_at_the_same_distance_are_ordered_by_hash() {
    let mut first = frame(0, 0.0, 0.1);
    first.classification.matches = vec![entry('d', 1, 3), entry('b', 1, 3)];
    let out = Scan::assemble(vec![first], &view(Aggregation::Max, None, 1.0), None);
    let hashes: Vec<char> = out
        .aggregated
        .matches
        .iter()
        .filter_map(|m| m.hash.chars().next())
        .collect();
    assert_eq!(hashes, ['b', 'd']);
}

#[test]
fn a_scan_lists_a_match_its_confirm_rule_did_not_confirm() {
    // A lone frame matches; its neighbours score low.
    let listed = entry('a', 1, 25);
    let mut lone = frame(1, 5.0, 0.9);
    lone.classification.matches = vec![listed.clone()];
    let samples = vec![frame(0, 4.75, 0.3), lone, frame(2, 5.25, 0.02)];
    let out = Scan::assemble(
        samples,
        &view(Aggregation::Max, CONFIRM, 10.0),
        Some(&trigger(&[1], 0.85)),
    );
    // The video's score is capped by the unconfirmed frame's surroundings,
    // but the entry the frame matched is still listed, from the raw frame.
    assert!((nsfw(&out) - 0.3).abs() < 1e-6);
    assert!(out.segments.is_empty());
    assert_eq!(out.aggregated.matches, [ListMatch { at: 5.0, ..listed }]);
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
