use std::path::Path;

use super::tool::{INPUT_GUARD, SHORT_TIMEOUT, Tool};
use crate::error::MediaError;

/// Video metadata from `ffprobe`.
#[derive(Debug, Clone)]
pub struct VideoInfo {
    /// Duration in seconds.
    pub duration: f64,
    /// Presentation time of the first frame, in seconds (non-zero e.g. for many
    /// MPEG-TS files). Frame timestamps reported by ffmpeg are absolute; sampling
    /// works in time relative to this.
    pub start_time: f64,
    /// Average frame rate (frames per second).
    pub fps: f64,
    /// Total frame count, if ffprobe reported it.
    pub frame_count: Option<u64>,
    /// The size frames are decoded at: upright, after the stream's rotation
    /// (a portrait phone video is stored landscape with a quarter turn to
    /// apply, which ffmpeg applies when decoding).
    pub width: u32,
    pub height: u32,
}

impl VideoInfo {
    /// Probe a video file for duration, frame rate, and dimensions.
    pub async fn probe(path: &Path) -> Result<Self, MediaError> {
        let mut cmd = Tool::Ffprobe.command();
        cmd.args(INPUT_GUARD)
            .args([
                "-v", "error", "-print_format", "json", "-show_format", "-show_streams",
            ])
            .arg(path);
        let stdout = Tool::Ffprobe.run(&mut cmd, SHORT_TIMEOUT).await?.stdout;
        Self::from_ffprobe_json(&stdout)
    }

    pub(super) fn from_ffprobe_json(stdout: &[u8]) -> Result<Self, MediaError> {
        let v: serde_json::Value = serde_json::from_slice(stdout)
            .map_err(|e| MediaError::Parse(format!("ffprobe json: {e}")))?;

        let video = v
            .get("streams")
            .and_then(|s| s.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|s| s.get("codec_type").and_then(|c| c.as_str()) == Some("video"))
            })
            .ok_or_else(|| MediaError::Parse("ffprobe: no video stream".into()))?;

        let width = video
            .get("width")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u32;
        let height = video
            .get("height")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u32;
        // ffmpeg decodes frames upright, so a quarter turn swaps the sides.
        let (width, height) = if quarter_turned(video) {
            (height, width)
        } else {
            (width, height)
        };

        let fps = video
            .get("avg_frame_rate")
            .and_then(|x| x.as_str())
            .and_then(parse_rational)
            .or_else(|| {
                video
                    .get("r_frame_rate")
                    .and_then(|x| x.as_str())
                    .and_then(parse_rational)
            })
            .filter(|f| f.is_finite() && *f > 0.0)
            .unwrap_or(0.0);

        let duration = v
            .get("format")
            .and_then(|f| f.get("duration"))
            .and_then(|d| d.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| {
                video
                    .get("duration")
                    .and_then(|d| d.as_str())
                    .and_then(|s| s.parse::<f64>().ok())
            })
            // Container metadata is untrusted: a NaN / infinite duration would make
            // the sampling loops run forever, so treat it as unknown.
            .filter(|d| d.is_finite() && *d >= 0.0)
            .unwrap_or(0.0);

        let start_time = v
            .get("format")
            .and_then(|f| f.get("start_time"))
            .and_then(|s| s.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|s| s.is_finite())
            .unwrap_or(0.0);

        let frame_count = video
            .get("nb_frames")
            .and_then(|n| n.as_str())
            .and_then(|s| s.parse::<u64>().ok());

        // Reject still images handed to a video field: ffmpeg will happily "probe" a
        // PNG/JPEG as a 1-frame stream, but it is not a video.
        let format_name = v
            .get("format")
            .and_then(|f| f.get("format_name"))
            .and_then(|s| s.as_str())
            .unwrap_or("");
        let codec = video
            .get("codec_name")
            .and_then(|c| c.as_str())
            .unwrap_or("");
        if is_image_only(format_name, codec, duration, frame_count) {
            return Err(MediaError::Ffmpeg(format!(
                "expected a video but got a still image (format '{format_name}', codec '{codec}')"
            )));
        }

        Ok(Self {
            duration,
            start_time,
            fps,
            frame_count,
            width,
            height,
        })
    }

    /// The latest timestamp worth seeking to. Imprecise container durations and
    /// variable frame rates mean a timestamp at (or fractionally beyond) `duration`
    /// decodes to nothing, so every sample stays at least one frame-duration short
    /// of the end.
    pub(crate) fn max_seek(&self) -> f64 {
        let guard = if self.fps > 0.0 {
            (1.0 / self.fps).max(1e-3)
        } else {
            0.05
        };
        (self.duration - guard).max(0.0)
    }

    /// `t`, a presentation time ffmpeg reports, as seconds from the start of
    /// the video. Below 0 for a time before the first frame's.
    pub(crate) fn relative(&self, t: f64) -> f64 {
        t - self.start_time
    }

    /// The presentation time of `t` seconds from the start of the video.
    pub(crate) fn absolute(&self, t: f64) -> f64 {
        t + self.start_time
    }
}

/// Whether ffmpeg decodes a video stream's frames with their sides swapped:
/// when its rotation, rounded to a whole degree as ffmpeg rounds it, is a
/// quarter or three-quarter turn (other angles are rotated within the frame's
/// own size). The rotation comes from the display matrix when ffprobe prints
/// it (its `rotation` field is cut to a whole degree, not rounded), else from
/// that field, else from the `rotate` tag older files carry.
fn quarter_turned(stream: &serde_json::Value) -> bool {
    let side_data = stream
        .get("side_data_list")
        .and_then(|l| l.as_array())
        .map(std::vec::Vec::as_slice)
        .unwrap_or_default();
    let matrix = side_data
        .iter()
        .find_map(|d| display_rotation(d.get("displaymatrix")?.as_str()?));
    let field = || side_data.iter().find_map(|d| d.get("rotation")?.as_f64());
    let tag = || {
        stream
            .get("tags")
            .and_then(|t| t.get("rotate"))
            .and_then(|r| r.as_str())
            .and_then(|r| r.trim().parse::<f64>().ok())
    };
    matrix
        .or_else(field)
        .or_else(tag)
        .filter(|r| r.is_finite())
        .is_some_and(|r| (r.round() as i64).rem_euclid(180) == 90)
}

/// The rotation in degrees of a display matrix as ffprobe prints it (three
/// rows `index: a b c` of 16.16 fixed-point numbers), computed as libavutil's
/// `av_display_rotation_get` does.
fn display_rotation(matrix: &str) -> Option<f64> {
    let m: Vec<f64> = matrix
        .lines()
        .filter_map(|row| row.split_once(':'))
        .flat_map(|(_, values)| values.split_whitespace().map(str::parse::<f64>))
        .collect::<Result<_, _>>()
        .ok()?;
    if m.len() != 9 {
        return None;
    }
    let fixed = |x: f64| x / 65536.0;
    let scale_x = fixed(m[0]).hypot(fixed(m[3]));
    let scale_y = fixed(m[1]).hypot(fixed(m[4]));
    if scale_x == 0.0 || scale_y == 0.0 {
        return None;
    }
    Some(
        -(fixed(m[1]) / scale_y)
            .atan2(fixed(m[0]) / scale_x)
            .to_degrees(),
    )
}

/// Whether an ffprobe result describes a still image rather than a video. Image
/// demuxers (`image2`, `*_pipe`, `apng`) are conclusive; otherwise a known
/// still-image codec with at most one frame and no real duration is treated as an
/// image. Animated formats (e.g. multi-frame GIF) have >1 frame and pass.
fn is_image_only(format_name: &str, codec: &str, duration: f64, frame_count: Option<u64>) -> bool {
    let image_format = format_name
        .split(',')
        .any(|f| f == "image2" || f == "apng" || f.ends_with("_pipe"));
    if image_format {
        return true;
    }
    const STILL_CODECS: &[&str] = &["png", "mjpeg", "bmp", "tiff", "webp", "gif"];
    let single_frame = frame_count.is_none_or(|n| n <= 1);
    STILL_CODECS.contains(&codec) && single_frame && duration <= 0.0
}

/// Parse a `"num/den"` rational (an ffmpeg frame rate) into f64.
fn parse_rational(s: &str) -> Option<f64> {
    let mut it = s.split('/');
    let num: f64 = it.next()?.parse().ok()?;
    let den: f64 = it.next().unwrap_or("1").parse().ok()?;
    (den != 0.0).then_some(num / den)
}
