use apollo_config::{SamplingKind, SamplingStep};

use super::planner::within_budget;
use super::{Confirm, DEDUPE_TOLERANCE, MAX_PLANNED_FRAMES, Planner};
use crate::dto::FrameRef;
use crate::error::MediaError;
use crate::ffmpeg::VideoInfo;
use crate::share::VideoShare;
use crate::testing::{have_ffmpeg, sample_share};

const RULE: Confirm = Confirm {
    frames: 1,
    window: 0.25,
};

fn info(duration: f64, fps: f64) -> VideoInfo {
    VideoInfo {
        duration,
        start_time: 0.0,
        fps,
        frame_count: None,
        width: 0,
        height: 0,
    }
}

fn step(n: u32, method: SamplingKind, count: Option<u32>, fps: Option<f64>) -> SamplingStep {
    SamplingStep {
        step: n,
        method,
        fps,
        count,
        random: false,
        nth: None,
        threshold: None,
        min_gap: None,
        min_score: None,
        window: None,
    }
}

fn share(info: VideoInfo) -> VideoShare {
    VideoShare::new("unused".into(), info)
}

fn refine_step(n: u32, min_score: f32, window: f64, fps: f64) -> SamplingStep {
    SamplingStep {
        min_score: Some(min_score),
        window: Some(window),
        ..step(n, SamplingKind::Refine, None, Some(fps))
    }
}

fn frame(index: u32, timestamp: f64) -> FrameRef {
    FrameRef {
        index,
        timestamp,
        keyframe: false,
    }
}

/// Build the whole ordered, de-duplicated frame plan for a video at once — the
/// frames a [`Planner`] gives over all its steps. `refine` steps are left out:
/// they are planned from the scores ([`Planner::refine`]).
async fn plan(
    share: &VideoShare, steps: &[SamplingStep], budget: Option<usize>, seed: u64,
) -> Result<Vec<FrameRef>, MediaError> {
    let mut planner = Planner::new(share.info(), steps, budget, seed);
    let mut frames = Vec::new();
    while let Some(step) = planner.next_step(share).await? {
        frames.extend(step);
    }
    Ok(frames)
}

#[tokio::test]
async fn plan_dedupes_overlapping_steps() {
    // Two identical uniform steps: the second is fully de-duplicated.
    let steps = vec![
        step(1, SamplingKind::Uniform, Some(3), None),
        step(2, SamplingKind::Uniform, Some(3), None),
    ];
    let frames = plan(&share(info(9.0, 30.0)), &steps, None, 0)
        .await
        .unwrap();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0].index, 0);
    assert!((frames[0].timestamp - 1.5).abs() < 1e-9);
    assert!((frames[2].timestamp - 7.5).abs() < 1e-9);
}

#[tokio::test]
async fn plan_orders_cheap_step_first_then_merges() {
    // step 1: 2 uniform frames at [2,6]; step 2: fps=1 at 0..7, minus dupes.
    let steps = vec![
        step(1, SamplingKind::Uniform, Some(2), None),
        step(2, SamplingKind::Fps, None, Some(1.0)),
    ];
    let frames = plan(&share(info(8.0, 30.0)), &steps, None, 0)
        .await
        .unwrap();
    // step1 -> [2,6]; step2 -> 0..7 drop 2 and 6 -> [0,1,3,4,5,7]; total 8
    assert_eq!(frames.len(), 8);
    assert!((frames[0].timestamp - 2.0).abs() < 1e-9); // cheap step first
    assert!((frames[1].timestamp - 6.0).abs() < 1e-9);
}

#[tokio::test]
async fn plan_never_seeks_past_last_frame() {
    // Dense uniform sampling would otherwise place a frame essentially at the
    // very end of the clip, where ffmpeg can decode nothing. Every planned
    // timestamp must stay at least one frame-duration short of the end.
    let frames = plan(
        &share(info(60.0, 30.0)),
        &[step(1, SamplingKind::Uniform, Some(2000), None)],
        None,
        0,
    )
    .await
    .unwrap();
    let max_seek = 60.0 - 1.0 / 30.0;
    assert!(!frames.is_empty());
    assert!(frames.iter().all(|f| f.timestamp <= max_seek + 1e-9));
}

#[tokio::test]
async fn random_uniform_frames_follow_the_seed() {
    let random = SamplingStep {
        random: true,
        ..step(1, SamplingKind::Uniform, Some(8), None)
    };
    let times = |frames: Vec<FrameRef>| frames.iter().map(|f| f.timestamp).collect::<Vec<_>>();
    let plan_with = |steps: Vec<SamplingStep>, seed| async move {
        times(
            plan(&share(info(60.0, 30.0)), &steps, None, seed)
                .await
                .unwrap(),
        )
    };
    let a = plan_with(vec![random.clone()], 1).await;
    // One frame in each eighth of the video, all planned at once.
    assert_eq!(a.len(), 8);
    for (i, t) in a.iter().enumerate() {
        assert!((i as f64 * 7.5..(i + 1) as f64 * 7.5).contains(t), "{t}");
    }
    // The same seed (a retry, a resume, another model) gives the same frames;
    // another seed (another task) gives others.
    assert_eq!(a, plan_with(vec![random.clone()], 1).await);
    assert_ne!(a, plan_with(vec![random], 2).await);
    // Steps without `random` ignore the seed.
    let fixed = step(1, SamplingKind::Uniform, Some(8), None);
    assert_eq!(
        plan_with(vec![fixed.clone()], 1).await,
        plan_with(vec![fixed], 2).await
    );
}

#[tokio::test]
async fn plan_is_capped() {
    // 200k well-separated frames would all survive dedupe; the cap holds.
    let frames = plan(
        &share(info(10_000_000.0, 30.0)),
        &[step(1, SamplingKind::Uniform, Some(200_000), None)],
        None,
        0,
    )
    .await
    .unwrap();
    assert_eq!(frames.len(), MAX_PLANNED_FRAMES);
}

#[tokio::test]
async fn plan_leaves_refine_steps_out() {
    let steps = vec![
        step(1, SamplingKind::Uniform, Some(2), None),
        refine_step(2, 0.1, 1.0, 5.0),
    ];
    let frames = plan(&share(info(8.0, 30.0)), &steps, None, 0)
        .await
        .unwrap();
    assert_eq!(frames.len(), 2);
}

#[test]
fn refine_looks_closer_only_around_ambiguous_frames() {
    // Planned frames at 2s (confident clean), 5s (ambiguous), 8s (above the
    // trigger: the scan would have stopped, but refine must not anchor on it).
    let scored = [
        (frame(0, 2.0), 0.001),
        (frame(1, 5.0), 0.4),
        (frame(2, 8.0), 0.95),
    ];
    let steps = [refine_step(4, 0.1, 1.0, 2.0)];
    let extra = Planner::refine(&info(20.0, 30.0), &steps, &scored, 0.85, 3, usize::MAX);
    let times: Vec<f64> = extra.iter().map(|f| f.timestamp).collect();
    // +-1s at 2 fps around 5s (nearest first), minus 5s itself (planned).
    assert_eq!(times, vec![4.5, 5.5, 4.0, 6.0]);
    assert_eq!(
        extra.iter().map(|f| f.index).collect::<Vec<_>>(),
        vec![3, 4, 5, 6]
    );
}

#[test]
fn refine_merges_overlapping_windows_and_stays_in_bounds() {
    // Two nearby ambiguous frames share their windows; one at the start
    // clamps to 0 rather than seeking before the video.
    let scored = [
        (frame(0, 0.2), 0.3),
        (frame(1, 10.0), 0.3),
        (frame(2, 10.5), 0.3),
    ];
    let steps = [refine_step(2, 0.1, 1.0, 2.0)];
    let extra = Planner::refine(&info(11.0, 30.0), &steps, &scored, 0.85, 3, usize::MAX);
    let times: Vec<f64> = extra.iter().map(|f| f.timestamp).collect();
    let max_seek = 11.0 - 1.0 / 30.0;
    assert!(times.iter().all(|&t| (0.0..=max_seek).contains(&t)));
    // No two frames (planned or new) closer than the dedupe tolerance.
    let mut all: Vec<f64> = times.iter().copied().chain([0.2, 10.0, 10.5]).collect();
    all.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert!(all.windows(2).all(|w| w[1] - w[0] > DEDUPE_TOLERANCE));
    // Identical inputs plan identical frames (resume relies on this).
    assert_eq!(
        extra,
        Planner::refine(&info(11.0, 30.0), &steps, &scored, 0.85, 3, usize::MAX)
    );
}

#[tokio::test]
async fn budget_keeps_earlier_steps_and_thins_the_one_that_overflows() {
    // uniform 4 on 8s -> [1,3,5,7]; fps 1 would add [0,2,4,6]. A budget of 6
    // keeps all of step 1 and 2 of step 2, spread evenly (the middle of each
    // half: 2 and 6), and step 3 gets nothing.
    let steps = vec![
        step(1, SamplingKind::Uniform, Some(4), None),
        step(2, SamplingKind::Fps, None, Some(1.0)),
        step(3, SamplingKind::Uniform, Some(3), None),
    ];
    let frames = plan(&share(info(8.0, 30.0)), &steps, Some(6), 0)
        .await
        .unwrap();
    let times: Vec<f64> = frames.iter().map(|f| f.timestamp).collect();
    assert_eq!(times, vec![1.0, 3.0, 5.0, 7.0, 2.0, 6.0]);
}

#[test]
fn budget_keeps_the_strongest_scene_cuts() {
    let cuts = vec![
        (1.0, Some(0.4)),
        (2.0, Some(0.9)),
        (3.0, Some(0.35)),
        (4.0, Some(0.6)),
    ];
    let kept: Vec<f64> = within_budget(cuts, 2).into_iter().map(|(t, _)| t).collect();
    assert_eq!(kept, vec![2.0, 4.0]);
}

#[test]
fn refine_spends_a_limit_on_the_most_ambiguous_frame_first() {
    let scored = [(frame(0, 2.0), 0.2), (frame(1, 8.0), 0.7)];
    let steps = [refine_step(4, 0.1, 1.0, 2.0)];
    let extra = Planner::refine(&info(20.0, 30.0), &steps, &scored, 0.85, 2, 3);
    let times: Vec<f64> = extra.iter().map(|f| f.timestamp).collect();
    // 0.7 at 8s is looked at first, nearest first; the limit stops at 3.
    assert_eq!(times, vec![7.5, 8.5, 7.0]);
}

#[test]
fn refine_adds_nothing_when_every_score_is_confident() {
    let scored = [(frame(0, 1.0), 0.0001), (frame(1, 3.0), 0.02)];
    let steps = [refine_step(2, 0.1, 2.0, 5.0)];
    assert!(Planner::refine(&info(10.0, 30.0), &steps, &scored, 0.85, 2, usize::MAX).is_empty());
}

fn steps() -> Vec<SamplingStep> {
    vec![
        step(1, SamplingKind::Uniform, Some(2), None),
        SamplingStep {
            threshold: Some(0.3),
            ..step(2, SamplingKind::Scene, None, None)
        },
    ]
}

#[tokio::test]
async fn a_later_steps_probe_only_runs_when_the_scan_reaches_it() {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let share = sample_share(dir.path()).await;
    let mut planner = Planner::new(share.info(), &steps(), None, 0);

    let first = planner.next_step(&share).await.unwrap().unwrap();
    assert_eq!(first.len(), 2);
    // Planning the uniform step ran no scene detection.
    assert_eq!(share.stats().probes_run, 0);
    assert_eq!(
        planner.upcoming().map(|s| s.method),
        Some(SamplingKind::Scene)
    );

    planner.next_step(&share).await.unwrap().unwrap();
    assert_eq!(share.stats().probes_run, 1);
    assert!(planner.next_step(&share).await.unwrap().is_none());
}

#[tokio::test]
async fn a_warmed_probe_runs_once_and_frames_match_planning_up_front() {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let share = sample_share(dir.path()).await;
    let mut planner = Planner::new(share.info(), &steps(), None, 0);
    let mut lazy = planner.next_step(&share).await.unwrap().unwrap();
    let warm = share.warm(planner.upcoming().unwrap());
    assert!(warm.is_some());
    lazy.extend(planner.next_step(&share).await.unwrap().unwrap());
    // Warm-up and planner asked for the same probe; it ran once (whichever
    // got there first ran it, the other waited for it).
    assert_eq!(share.stats().probes_run, 1);
    drop(warm);
    // Same frames and indices as planning every step at once.
    let eager = plan(&share, &steps(), None, 0).await.unwrap();
    assert_eq!(lazy, eager);
}

#[test]
fn targets_sit_either_side_with_derived_indices() {
    let two = Confirm {
        frames: 2,
        window: 0.5,
    };
    let t = two.targets(&info(60.0, 30.0), &frame(7, 10.0));
    let times: Vec<f64> = t.iter().map(|f| f.timestamp).collect();
    assert_eq!(times, vec![9.75, 10.25, 9.5, 10.5]);
    let base = Confirm::INDEX_BASE + 7 * Confirm::MAX_TARGETS;
    assert_eq!(
        t.iter().map(|f| f.index).collect::<Vec<_>>(),
        vec![base, base + 1, base + 2, base + 3]
    );
    // Same input, same frames: a resumed scan recognises them.
    assert_eq!(t, two.targets(&info(60.0, 30.0), &frame(7, 10.0)));
}

#[test]
fn targets_stay_in_the_video_and_never_cascade() {
    // At the very start the earlier target clamps onto the candidate and is
    // dropped; the later one remains.
    let t = RULE.targets(&info(60.0, 30.0), &frame(0, 0.0));
    assert_eq!(t.len(), 1);
    assert!((t[0].timestamp - 0.25).abs() < 1e-9);
    // A confirmation frame never asks for confirmation itself.
    assert!(
        RULE.targets(&info(60.0, 30.0), &frame(Confirm::INDEX_BASE + 3, 5.0))
            .is_empty()
    );
}

#[test]
fn a_lone_spike_is_not_confirmed_and_counts_as_its_surroundings() {
    // 0.9 at 5.0 with neighbours at 0.2 / 0.05: unconfirmed, scores as 0.2.
    let scored = [(4.75, 0.2), (5.0, 0.9), (5.25, 0.05), (9.0, 0.6)];
    assert!(!RULE.is_confirmed(&scored, 1, 0.85));
    assert!(!RULE.any_confirmed(&scored, 0.85));
    let eff = RULE.confirmed_scores(&scored, 0.85);
    assert_eq!(eff, vec![0.2, 0.2, 0.05, 0.6]);
}

#[test]
fn a_supported_trigger_is_confirmed_and_keeps_its_score() {
    // Two adjacent frames above the threshold confirm each other; a frame
    // just outside the window does not count.
    let scored = [(5.0, 0.95), (5.2, 0.9), (5.6, 0.99)];
    assert!(RULE.is_confirmed(&scored, 0, 0.85));
    assert!(RULE.is_confirmed(&scored, 1, 0.85));
    assert!(!RULE.is_confirmed(&scored, 2, 0.85));
    let eff = RULE.confirmed_scores(&scored, 0.85);
    assert_eq!(&eff[..2], &[0.95, 0.9]);
    assert!(eff[2] < 0.85);
}
