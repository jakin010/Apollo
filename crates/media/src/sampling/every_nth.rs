//! Every Nth decoded frame, converted to timestamps via the video frame rate.

use super::step_size::check_step_size;
use crate::error::MediaError;
use crate::ffmpeg::VideoInfo;

/// Highest frame rate believed from a container. The rate comes from the
/// (untrusted) file, so an absurd value is clamped rather than allowed to blow up
/// the number of timestamps generated.
pub const MAX_PLAUSIBLE_FPS: f64 = 240.0;

/// Timestamps for frames 0, nth, 2·nth, ... using the video's frame rate. A step
/// that would list more than [`super::MAX_STEP_TIMESTAMPS`] is refused.
pub fn timestamps(info: &VideoInfo, nth: u32) -> Result<Vec<f64>, MediaError> {
    // NaN / non-positive rates and NaN / infinite / non-positive durations would
    // make the loop below meaningless or endless.
    let usable = info.fps.is_finite() && info.fps > 0.0 && info.duration.is_finite();
    if nth == 0 || !usable || info.duration <= 0.0 {
        return Ok(Vec::new());
    }
    let fps = info.fps.min(MAX_PLAUSIBLE_FPS);
    check_step_size(
        "every_nth",
        info.duration * fps / f64::from(nth),
        info.duration,
    )?;
    let mut out = Vec::new();
    let mut frame = 0u64;
    loop {
        let t = frame as f64 / fps;
        if t >= info.duration {
            break;
        }
        out.push(t);
        frame += nth as u64;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampling::MAX_STEP_TIMESTAMPS;

    fn video(duration: f64, fps: f64) -> VideoInfo {
        VideoInfo {
            duration,
            start_time: 0.0,
            fps,
            frame_count: None,
            width: 0,
            height: 0,
        }
    }

    #[test]
    fn absurd_frame_rates_are_clamped() {
        // At most 10s * 240fps / nth frames, not 10s * 1e9fps.
        assert_eq!(timestamps(&video(10.0, 1.0e9), 10).unwrap().len(), 240);
    }

    #[test]
    fn an_ordinary_video_gets_every_nth_frame_below_its_duration() {
        assert_eq!(timestamps(&video(1.0, 4.0), 2).unwrap(), vec![0.0, 0.5]);
        assert_eq!(
            timestamps(&video(1.0, 4.0), 1).unwrap(),
            vec![0.0, 0.25, 0.5, 0.75]
        );
    }

    #[test]
    fn a_zero_nth_or_unusable_rate_or_duration_gives_no_timestamps() {
        assert!(timestamps(&video(10.0, 25.0), 0).unwrap().is_empty());
        assert!(timestamps(&video(10.0, 0.0), 1).unwrap().is_empty());
        assert!(timestamps(&video(10.0, f64::NAN), 1).unwrap().is_empty());
        assert!(timestamps(&video(0.0, 25.0), 1).unwrap().is_empty());
        assert!(timestamps(&video(f64::NAN, 25.0), 1).unwrap().is_empty());
        assert!(
            timestamps(&video(f64::INFINITY, 25.0), 1)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_step_of_exactly_the_bound_is_planned_in_full() {
        // 200 fps, every 2nd frame: 100 timestamps per second.
        let duration = MAX_STEP_TIMESTAMPS as f64 / 100.0;
        let times = timestamps(&video(duration, 200.0), 2).unwrap();
        assert_eq!(times.len(), MAX_STEP_TIMESTAMPS);
    }

    #[test]
    fn a_step_just_over_the_bound_is_refused() {
        let duration = (MAX_STEP_TIMESTAMPS + 1) as f64 / 100.0;
        let err = timestamps(&video(duration, 200.0), 2).unwrap_err();
        assert!(matches!(err, MediaError::Refused(_)), "{err}");
        assert!(err.to_string().contains("`every_nth`"), "{err}");
    }

    #[test]
    fn a_huge_finite_duration_is_refused_before_building_the_list() {
        let err = timestamps(&video(1.0e300, 25.0), 1).unwrap_err();
        assert!(matches!(err, MediaError::Refused(_)), "{err}");
    }

    #[test]
    fn a_refusal_for_a_huge_duration_keeps_its_message_short() {
        let message = timestamps(&video(1.0e300, 25.0), 1)
            .unwrap_err()
            .to_string();
        assert!(message.len() < 200, "{} chars: {message}", message.len());
        assert!(message.contains("about 2.50e301 frames"), "{message}");
    }
}
