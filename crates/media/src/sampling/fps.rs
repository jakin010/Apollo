//! Fixed frames-per-second sampling.

use super::step_size::check_step_size;
use crate::error::MediaError;
use crate::ffmpeg::VideoInfo;

/// Timestamps at a fixed rate: 0, 1/fps, 2/fps, ... up to (not including) the
/// video duration. A non-positive rate or a non-positive, NaN or infinite
/// duration gives none; a step that would list more than
/// [`super::MAX_STEP_TIMESTAMPS`] is refused.
pub fn timestamps(info: &VideoInfo, fps: f64) -> Result<Vec<f64>, MediaError> {
    let usable = fps.is_finite() && fps > 0.0 && info.duration.is_finite();
    if !usable || info.duration <= 0.0 {
        return Ok(Vec::new());
    }
    check_step_size("fps", info.duration * fps, info.duration)?;
    // With at most MAX_STEP_TIMESTAMPS steps of 1/fps, `t` stays far below the
    // point where adding `step` no longer changes it, so the loop ends.
    let step = 1.0 / fps;
    let mut out = Vec::new();
    let mut t = 0.0;
    while t < info.duration {
        out.push(t);
        t += step;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampling::MAX_STEP_TIMESTAMPS;

    fn video(duration: f64) -> VideoInfo {
        VideoInfo {
            duration,
            start_time: 0.0,
            fps: 25.0,
            frame_count: None,
            width: 64,
            height: 48,
        }
    }

    #[test]
    fn an_ordinary_video_gets_one_timestamp_per_step_below_its_duration() {
        assert_eq!(
            timestamps(&video(3.0), 2.0).unwrap(),
            vec![0.0, 0.5, 1.0, 1.5, 2.0, 2.5]
        );
    }

    #[test]
    fn a_non_positive_rate_or_duration_gives_no_timestamps() {
        assert!(timestamps(&video(10.0), 0.0).unwrap().is_empty());
        assert!(timestamps(&video(10.0), -1.0).unwrap().is_empty());
        assert!(timestamps(&video(10.0), f64::NAN).unwrap().is_empty());
        assert!(timestamps(&video(0.0), 1.0).unwrap().is_empty());
        assert!(timestamps(&video(-5.0), 1.0).unwrap().is_empty());
    }

    #[test]
    fn a_nan_or_infinite_duration_gives_no_timestamps() {
        assert!(timestamps(&video(f64::NAN), 1.0).unwrap().is_empty());
        assert!(timestamps(&video(f64::INFINITY), 1.0).unwrap().is_empty());
    }

    #[test]
    fn a_step_of_exactly_the_bound_is_planned_in_full() {
        let duration = 2.0 * MAX_STEP_TIMESTAMPS as f64;
        let times = timestamps(&video(duration), 0.5).unwrap();
        assert_eq!(times.len(), MAX_STEP_TIMESTAMPS);
    }

    #[test]
    fn a_step_one_frame_over_the_bound_is_refused() {
        let duration = 2.0 * (MAX_STEP_TIMESTAMPS + 1) as f64;
        let err = timestamps(&video(duration), 0.5).unwrap_err();
        assert!(matches!(err, MediaError::Refused(_)), "{err}");
        assert!(err.to_string().contains("`fps`"), "{err}");
    }

    #[test]
    fn a_huge_finite_duration_is_refused_instead_of_looping_forever() {
        let err = timestamps(&video(1.0e300), 1.0).unwrap_err();
        assert!(matches!(err, MediaError::Refused(_)), "{err}");
    }

    #[test]
    fn a_refusal_for_a_huge_duration_keeps_its_message_short() {
        let message = timestamps(&video(1.0e300), 1.0).unwrap_err().to_string();
        assert!(message.len() < 200, "{} chars: {message}", message.len());
        assert!(message.contains("a 1.00e300s video"), "{message}");
    }

    #[test]
    fn a_refusal_for_an_ordinary_overlong_video_prints_plain_numbers() {
        let duration = 2.0 * (MAX_STEP_TIMESTAMPS + 1) as f64;
        let message = timestamps(&video(duration), 0.5).unwrap_err().to_string();
        assert!(message.contains("about 10000001 frames"), "{message}");
        assert!(message.contains("a 20000002s video"), "{message}");
    }
}
