use std::path::Path;

use super::keyframes::{parse_float_lines, parse_keyframe_packets};
use super::scene::{parse_scene_cuts, parse_showinfo_pts};
use super::{VideoInfo, extract_frame, scene_cuts};
use crate::testing::have_ffmpeg;

#[test]
fn scene_cuts_pair_times_with_scores() {
    let err = b"[Parsed_metadata_1 @ 0x1] frame:0    pts:32768   pts_time:2.133333\n\
[Parsed_metadata_1 @ 0x1] lavfi.scene_score=0.300658\n\
noise line\n\
[Parsed_metadata_1 @ 0x1] frame:1    pts:105984  pts_time:6.9\n\
[Parsed_metadata_1 @ 0x1] lavfi.scene_score=0.454537\n";
    assert_eq!(
        parse_scene_cuts(err),
        vec![(2.133333, 0.300658), (6.9, 0.454537)]
    );
}

#[test]
fn showinfo_times_parse_including_negative() {
    let err = b"n:   0 pts:  153600 pts_time:10      duration: 512 duration_time:0.0333\n\
                n:   1 pts:   -1024 pts_time:-0.0667 pos: 1\n";
    assert_eq!(parse_showinfo_pts(err), vec![10.0, -0.0667]);
}

#[test]
fn probe_reads_start_time() {
    let json = br#"{"streams":[{"codec_type":"video","codec_name":"h264","width":64,"height":64,
        "avg_frame_rate":"25/1"}],
        "format":{"format_name":"mpegts","duration":"10.0","start_time":"1.400000"}}"#;
    let info = VideoInfo::from_ffprobe_json(json).unwrap();
    assert_eq!(info.start_time, 1.4);
}

#[test]
fn probe_reports_the_upright_size_of_rotated_video() {
    let probe = |extra: &str| {
        let json = format!(
            r#"{{"streams":[{{"codec_type":"video","codec_name":"h264","width":1920,"height":1080,
            "avg_frame_rate":"30/1"{extra}}}],"format":{{"format_name":"mov,mp4","duration":"5"}}}}"#
        );
        let info = VideoInfo::from_ffprobe_json(json.as_bytes()).unwrap();
        (info.width, info.height)
    };
    assert_eq!(probe(""), (1920, 1080));
    let matrix = |r: &str| {
        format!(r#","side_data_list":[{{"side_data_type":"Display Matrix","rotation":{r}}}]"#)
    };
    assert_eq!(probe(&matrix("90")), (1080, 1920));
    assert_eq!(probe(&matrix("-90")), (1080, 1920));
    assert_eq!(probe(&matrix("270")), (1080, 1920));
    assert_eq!(probe(&matrix("180")), (1920, 1080));
    // ffmpeg rotates other angles within the frame's size.
    assert_eq!(probe(&matrix("60")), (1920, 1080));
    assert_eq!(probe(&matrix("-45")), (1920, 1080));
    // The display matrix itself, rounded as ffmpeg rounds it, wins over
    // the `rotation` field ffprobe cuts to a whole degree.
    let exact = |degrees: f64, printed: i32| {
        let r = (-degrees).to_radians();
        let (c, s) = ((r.cos() * 65536.0) as i64, (r.sin() * 65536.0) as i64);
        format!(
            r#","side_data_list":[{{"side_data_type":"Display Matrix","displaymatrix":"\n00000000: {c} {s} 0\n00000001: {} {c} 0\n00000002: 0 0 1073741824\n","rotation":{printed}}}]"#,
            -s
        )
    };
    assert_eq!(probe(&exact(90.0, 90)), (1080, 1920));
    assert_eq!(probe(&exact(-89.99, -89)), (1080, 1920));
    assert_eq!(probe(&exact(89.6, 89)), (1080, 1920));
    assert_eq!(probe(&exact(90.6, 90)), (1920, 1080));
    assert_eq!(probe(&exact(89.4, 89)), (1920, 1080));
    assert_eq!(probe(r#","tags":{"rotate":"90"}"#), (1080, 1920));
    assert_eq!(probe(r#","tags":{"rotate":"0"}"#), (1920, 1080));
}

#[test]
fn probe_rejects_non_finite_metadata() {
    let json = br#"{"streams":[{"codec_type":"video","codec_name":"h264","width":64,"height":64,
        "avg_frame_rate":"1/0","r_frame_rate":"0/0"}],
        "format":{"format_name":"mov,mp4","duration":"inf"}}"#;
    let info = VideoInfo::from_ffprobe_json(json).unwrap();
    assert_eq!(info.duration, 0.0);
    assert_eq!(info.fps, 0.0);
}

#[test]
fn keyframe_lines_tolerate_trailing_separator() {
    let out = b"0.000000,\n2.000000\n\n4.500000\nN/A\n";
    assert_eq!(parse_float_lines(out), vec![0.0, 2.0, 4.5]);
}

#[test]
fn keyframe_packets_keep_flagged_times_in_order() {
    // Packets come in decode order; side-data lines and N/A times are skipped.
    let out = b"0.000000,K__\n0.133333,___\n0.066667,___\n10.416667,K_\nN/A,K__\n\
                5.200000,K\n5.200000,K\n12.5,__D\n";
    assert_eq!(parse_keyframe_packets(out), vec![0.0, 5.2, 10.416667]);
}

// Below: against the real ffmpeg. Skipped when ffmpeg (or libx264, for the
// controlled frame types) is not installed.

/// 2 s of 64x48 test pattern at 24 fps in a fixed I B B B P pattern (no
/// B-frame references), with frame 26 — a non-reference B-frame — replaced
/// by a solid red frame: a one-frame insert no keyframe marks.
fn insert_on_b_frame(dir: &Path) -> Option<std::path::PathBuf> {
    let path = dir.join("b_insert.mp4");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=64x48:rate=24:duration=2")
        .args(["-f", "lavfi", "-i"])
        .arg("color=c=red:size=64x48:rate=24:duration=2")
        .args(["-filter_complex", "[0:v][1:v]overlay=enable='eq(n,26)'"])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-x264-params"])
        .arg("keyint=48:scenecut=0:b-adapt=0:bframes=3:b-pyramid=none")
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    ok.then_some(path)
}

fn frame_types(path: &Path) -> Vec<String> {
    let out = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "frame=pict_type", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim_matches(',').to_string())
        .collect()
}

#[tokio::test]
async fn a_rotated_video_is_probed_and_decoded_upright() {
    if !have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (plain, rotated) = (dir.path().join("plain.mp4"), dir.path().join("rot.mp4"));
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=96x64:rate=10")
        .args(["-t", "1", "-pix_fmt", "yuv420p"])
        .arg(&plain)
        .status()
        .is_ok_and(|s| s.success())
        && std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-display_rotation", "90", "-i"])
            .arg(&plain)
            .args(["-c", "copy"])
            .arg(&rotated)
            .status()
            .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("skipping: ffmpeg cannot write a rotated video");
        return;
    }
    let info = VideoInfo::probe(&rotated).await.unwrap();
    assert_eq!((info.width, info.height), (64, 96));
    // A frame decodes at that size.
    let frame = extract_frame(&rotated, 0.5, None).await.unwrap();
    assert_eq!((frame.width, frame.height), (64, 96));
}

#[tokio::test]
async fn finds_a_cut_on_a_non_reference_frame() {
    if !have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let Some(path) = insert_on_b_frame(dir.path()) else {
        eprintln!("skipping: ffmpeg has no libx264");
        return;
    };
    assert_eq!(
        frame_types(&path)[26],
        "B",
        "the insert must sit on a B-frame"
    );

    let cuts = scene_cuts(&path, 0.3).await.unwrap();
    let at = 26.0 / 24.0;
    assert!(
        cuts.iter().any(|(t, _)| (t - at).abs() < 0.01),
        "no cut at {at:.3} s: {cuts:?}"
    );
}
