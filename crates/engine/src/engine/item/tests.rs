use std::sync::Arc;
use std::time::SystemTime;

use apollo_domain::{Classification, DecodedImage, SystemTimeExt, TextOutput};
use apollo_inference::DecodedImageExt as _;
use apollo_media::{LocalMedia, VideoInfo, VideoShare};

use super::fetch::blake3_hex;
use super::fetched::{Fetched, has_text, text_input_hash};
use super::model::unmatched;
use super::still_image::StillImage;
use crate::Engine;
use crate::error::EngineError;
use crate::worker::InputShape;

#[test]
fn hashes_left_for_a_database_list_are_never_passed_on_unmatched() {
    let clear = Classification::default();
    assert!(unmatched("hash", std::slice::from_ref(&clear)).is_ok());
    let left = Classification {
        match_hashes: vec![[1, 2, 3, 4]],
        ..Classification::default()
    };
    let err = unmatched("hash", &[clear, left]).unwrap_err();
    assert!(
        matches!(err, EngineError::ModelUnavailable(ref m) if m.contains("model 'hash'")),
        "{err:?}"
    );
}

#[test]
fn read_text_is_cached_by_the_text() {
    let still = Fetched::Image(StillImage::new(photo(4, 4)));
    // An image's text keys like the same text sent directly.
    assert_eq!(
        text_input_hash(&TextOutput::still("hello"), &still),
        blake3_hex(b"hello")
    );
    // A video's parts key with their times and the video's length.
    let parts = TextOutput::from_frames([(1.0, "hello"), (2.0, "hello"), (5.0, "bye")]);
    let video = |duration: f64| {
        let info = VideoInfo {
            duration,
            start_time: 0.0,
            fps: 25.0,
            frame_count: None,
            width: 64,
            height: 48,
        };
        Fetched::Video {
            _media: LocalMedia::adopt(std::env::temp_dir().join("apollo-unused.mp4")),
            share: Arc::new(VideoShare::new("unused.mp4".into(), info.clone())),
            info,
        }
    };
    let a = text_input_hash(&parts, &video(10.0));
    assert_ne!(a, blake3_hex(parts.text.as_bytes()));
    assert_ne!(a, text_input_hash(&parts, &video(20.0)));
    let moved = TextOutput::from_frames([(1.0, "hello"), (3.0, "hello"), (5.0, "bye")]);
    assert_ne!(a, text_input_hash(&moved, &video(10.0)));
    // Frames without text bound the segments, so they are part of the key.
    let gap = TextOutput::from_frames([(1.0, "hello"), (2.0, "hello"), (3.0, ""), (5.0, "bye")]);
    assert_ne!(a, text_input_hash(&gap, &video(10.0)));
    // Nothing to classify: blank text, a video with no parts.
    assert!(!has_text(&TextOutput::still(" \n"), &still));
    assert!(has_text(&TextOutput::still("hi"), &still));
    assert!(!has_text(
        &TextOutput::from_frames([(0.0, "")]),
        &video(10.0)
    ));
}

fn photo(width: u32, height: u32) -> DecodedImage {
    DecodedImage {
        width,
        height,
        data: (0..width * height * 3).map(|i| (i % 251) as u8).collect(),
    }
}

fn shape(size: u32, resize_ahead: bool) -> InputShape {
    InputShape { size, resize_ahead }
}

#[tokio::test]
async fn models_that_resize_get_one_shared_copy_per_size() {
    let still = StillImage::new(photo(90, 60));
    let (a, b) = tokio::join!(
        still.input_for(shape(16, true)),
        still.input_for(shape(16, true))
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(Arc::ptr_eq(&a, &b), "concurrent models share one resize");
    assert_eq!((a.width, a.height), (16, 16));
    let expected = still.full.resized_to_input(16).unwrap();
    assert_eq!(a.data, expected.data);

    let again = still.input_for(shape(16, true)).await.unwrap();
    assert!(Arc::ptr_eq(&a, &again), "later steps reuse it");
    let other = still.input_for(shape(8, true)).await.unwrap();
    assert_eq!((other.width, other.height), (8, 8));
}

#[tokio::test]
async fn the_full_image_when_resizing_is_not_wanted_or_needed() {
    let still = StillImage::new(photo(90, 60));
    // A model that reads the full image (pdq).
    let full = still.input_for(shape(512, false)).await.unwrap();
    assert!(Arc::ptr_eq(&full, &still.full));

    // Already the model's size: nothing to resize.
    let square = StillImage::new(photo(16, 16));
    let same = square.input_for(shape(16, true)).await.unwrap();
    assert!(Arc::ptr_eq(&same, &square.full));
}

async fn engine_with_cache_ttl(dir: &tempfile::TempDir, ttl: Option<u64>) -> Engine {
    let ttl = ttl.map(|t| format!("ttl_secs = {t}\n")).unwrap_or_default();
    let mut config = format!("[cache]\n{ttl}")
        .parse::<apollo_config::Config>()
        .unwrap();
    config.database = apollo_config::DatabaseConfig {
        sqlite: Some(apollo_config::SqliteConfig {
            path: dir.path().join("apollo.db").to_string_lossy().into_owned(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let storage = apollo_storage::open(&config.database).await.unwrap();
    Engine::new(Arc::new(config), storage, None)
}

#[tokio::test]
async fn a_cache_ttl_of_u64_max_keeps_every_entry_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_with_cache_ttl(&dir, Some(u64::MAX)).await;
    let now = SystemTime::now().unix_secs();
    assert!(engine.cache_fresh_after() < now - 365 * 86_400);
}

#[tokio::test]
async fn a_cache_ttl_counts_back_from_now() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_with_cache_ttl(&dir, Some(3_600)).await;
    let before = SystemTime::now().unix_secs();
    let fresh_after = engine.cache_fresh_after();
    let after = SystemTime::now().unix_secs();
    assert!((before - 3_600..=after - 3_600).contains(&fresh_after));
}

#[tokio::test]
async fn no_cache_ttl_means_no_cutoff() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_with_cache_ttl(&dir, None).await;
    assert_eq!(engine.cache_fresh_after(), 0);
}
