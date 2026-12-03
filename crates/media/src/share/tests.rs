use std::sync::Arc;

use super::VideoShare;
use super::frame_store::{Claim, FrameKey, FrameSlot};
use crate::dto::FrameRequest;
use crate::testing::{have_ffmpeg, sample_share};

fn at(times: &[f64]) -> Vec<FrameRequest> {
    times
        .iter()
        .map(|&timestamp| FrameRequest {
            timestamp,
            keyframe: false,
        })
        .collect()
}

#[tokio::test]
async fn concurrent_scans_decode_each_frame_once() {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let share = sample_share(dir.path()).await;
    // Two scans asking at once, overlapping on 2.0 and 3.0.
    let (first, second) = (at(&[1.0, 2.0, 3.0]), at(&[2.0, 3.0, 4.0]));
    let (a, b) = tokio::join!(share.frames(&first, 32), share.frames(&second, 32));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!((a.len(), b.len()), (3, 3));
    // The overlapping frames are the very same images.
    assert!(Arc::ptr_eq(&a[1], &b[0]) && Arc::ptr_eq(&a[2], &b[1]));
    let stats = share.stats();
    assert_eq!(stats.frames_decoded, 4);
    assert_eq!(stats.frames_shared, 2);

    // Asked again later, a kept frame is served without decoding.
    let again = share.frames(&at(&[4.0]), 32).await.unwrap();
    assert!(Arc::ptr_eq(&again[0], &b[2]));
    assert_eq!(share.stats().frames_decoded, 4);
    // A different size is a different frame.
    share.frames(&at(&[4.0]), 16).await.unwrap();
    assert_eq!(share.stats().frames_decoded, 5);
}

#[tokio::test]
async fn frames_come_at_the_width_and_height_asked_for() {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let share = sample_share(dir.path()).await;
    let wide = share.frames_sized(&at(&[1.0]), 64, 28).await.unwrap();
    let w = &wide[0];
    assert_eq!((w.width, w.height, w.data.len()), (64, 28, 64 * 28 * 3));
    // The same size again is the same frame; a square of its width is not.
    let again = share.frames_sized(&at(&[1.0]), 64, 28).await.unwrap();
    assert!(Arc::ptr_eq(w, &again[0]));
    let square = share.frames(&at(&[1.0]), 64).await.unwrap();
    assert_eq!((square[0].width, square[0].height), (64, 64));
    assert_eq!(share.stats().frames_decoded, 2);
}

/// An empty slot for `timestamp` at `size` x `size`, as a failed or
/// cancelled decode leaves behind.
fn leave_empty_slot(share: &VideoShare, timestamp: f64, size: u32) -> FrameSlot {
    let key = FrameKey::new(timestamp, (size, size));
    let mut store = share.frames.lock().unwrap();
    drop(store.claim(key));
    match store.claim(key) {
        Claim::Theirs(slot) => slot,
        Claim::Mine(_) => panic!("the slot was claimed before"),
    }
}

#[tokio::test]
async fn two_scans_meeting_empty_leftover_slots_in_opposite_orders_both_finish() {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let share = sample_share(dir.path()).await;
    let x = leave_empty_slot(&share, 1.0, 32);
    let y = leave_empty_slot(&share, 2.0, 32);
    // Hold both slots so each scan queues on the first one it locks, then
    // let them go at once.
    let (held_x, held_y) = (x.lock_owned().await, y.lock_owned().await);
    let forward = tokio::spawn({
        let share = Arc::clone(&share);
        async move { share.frames(&at(&[1.0, 2.0]), 32).await }
    });
    let backward = tokio::spawn({
        let share = Arc::clone(&share);
        async move { share.frames(&at(&[2.0, 1.0]), 32).await }
    });
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    drop(held_x);
    drop(held_y);

    let both = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        (forward.await.unwrap(), backward.await.unwrap())
    })
    .await
    .expect("two scans locking empty slots in opposite orders deadlocked");
    let (a, b) = (both.0.unwrap(), both.1.unwrap());
    assert!(Arc::ptr_eq(&a[0], &b[1]) && Arc::ptr_eq(&a[1], &b[0]));
    assert_eq!(share.stats().frames_decoded, 2);
}

#[tokio::test]
async fn a_scan_asking_twice_for_a_frame_left_empty_decodes_it_once() {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let share = sample_share(dir.path()).await;
    leave_empty_slot(&share, 1.0, 32);
    let frames = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        share.frames(&at(&[1.0, 3.0, 1.0]), 32),
    )
    .await
    .expect("a scan asking twice for an empty slot waited on itself")
    .unwrap();
    assert_eq!(frames.len(), 3);
    assert!(Arc::ptr_eq(&frames[0], &frames[2]));
    assert!(!Arc::ptr_eq(&frames[0], &frames[1]));
    assert_eq!(share.stats().frames_decoded, 2);
}

#[tokio::test]
async fn a_scan_asking_twice_for_a_new_frame_decodes_it_once() {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let share = sample_share(dir.path()).await;
    let frames = share.frames(&at(&[2.0, 2.0]), 32).await.unwrap();
    assert!(Arc::ptr_eq(&frames[0], &frames[1]));
    let stats = share.stats();
    assert_eq!((stats.frames_decoded, stats.frames_shared), (1, 1));
}

#[tokio::test]
async fn concurrent_probes_run_once() {
    if !have_ffmpeg() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let share = sample_share(dir.path()).await;
    let (a, b) = tokio::join!(share.scene_cuts(0.3), share.scene_cuts(0.3));
    assert_eq!(a.unwrap(), b.unwrap());
    let (k1, k2) = tokio::join!(share.keyframes(), share.keyframes());
    assert_eq!(k1.unwrap(), k2.unwrap());
    let stats = share.stats();
    assert_eq!((stats.probes_run, stats.probes_shared), (2, 2));
    // Another threshold is another probe.
    share.scene_cuts(0.5).await.unwrap();
    assert_eq!(share.stats().probes_run, 3);
}
