use apollo_domain::{Input, MediaKind};

use super::Uploads;
use crate::error::EngineError;

fn uploads() -> (tempfile::TempDir, Uploads) {
    let dir = tempfile::tempdir().unwrap();
    let uploads = Uploads::new(dir.path().join("uploads"));
    (dir, uploads)
}

fn files(uploads: &Uploads) -> usize {
    std::fs::read_dir(uploads.dir()).map_or(0, Iterator::count)
}

#[tokio::test]
async fn a_staged_upload_is_an_owner_only_file_in_the_folder_with_its_blake3_and_size() {
    let (_dir, uploads) = uploads();
    let staged = uploads
        .stage(MediaKind::Image, b"content".to_vec())
        .await
        .unwrap();
    assert!(uploads.is_staged(staged.path()));
    assert_eq!(std::fs::read(staged.path()).unwrap(), b"content");
    assert_eq!(staged.blake3(), blake3::hash(b"content").as_bytes());
    assert_eq!(staged.size(), 7);
    assert_eq!(staged.kind(), MediaKind::Image);
    assert_eq!(
        staged.input(),
        Input::Bytes {
            path: staged.path().to_path_buf(),
            kind: MediaKind::Image
        }
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(staged.path()), 0o600);
        assert_eq!(mode(uploads.dir()), 0o700);
    }
}

#[tokio::test]
async fn an_upload_written_in_chunks_hashes_every_chunk() {
    let (_dir, uploads) = uploads();
    let mut upload = uploads.create(MediaKind::Video).await.unwrap();
    for chunk in [&b"one "[..], b"", b"two ", b"three"] {
        upload.write(chunk.to_vec()).await.unwrap();
    }
    assert_eq!(upload.size(), 13);
    let staged = upload.finish().unwrap();
    assert_eq!(std::fs::read(staged.path()).unwrap(), b"one two three");
    assert_eq!(staged.blake3(), blake3::hash(b"one two three").as_bytes());
}

#[tokio::test]
async fn a_dropped_staged_upload_is_removed_and_a_kept_one_stays() {
    let (_dir, uploads) = uploads();
    let dropped = uploads
        .stage(MediaKind::Image, b"a".to_vec())
        .await
        .unwrap();
    let path = dropped.path().to_path_buf();
    drop(dropped);
    assert!(!path.exists());

    let kept = uploads
        .stage(MediaKind::Image, b"b".to_vec())
        .await
        .unwrap();
    let path = kept.path().to_path_buf();
    kept.keep();
    assert!(path.exists());
}

#[tokio::test]
async fn an_upload_dropped_before_it_finished_is_removed() {
    let (_dir, uploads) = uploads();
    let mut upload = uploads.create(MediaKind::Image).await.unwrap();
    upload.write(b"part".to_vec()).await.unwrap();
    assert_eq!(files(&uploads), 1);
    drop(upload);
    assert_eq!(files(&uploads), 0);
}

#[tokio::test]
async fn an_empty_upload_is_refused_and_removed() {
    let (_dir, uploads) = uploads();
    let refused = uploads.stage(MediaKind::Image, Vec::new()).await;
    assert!(
        matches!(&refused, Err(EngineError::Invalid(m)) if m == "the upload has no content"),
        "{refused:?}"
    );
    assert_eq!(files(&uploads), 0);
}

#[tokio::test]
async fn an_upload_matches_what_the_request_expected_or_is_refused_naming_what_differs() {
    let (_dir, uploads) = uploads();
    let staged = uploads
        .stage(MediaKind::Image, b"content".to_vec())
        .await
        .unwrap();
    let hash = *blake3::hash(b"content").as_bytes();
    let other = *blake3::hash(b"other").as_bytes();
    assert!(staged.check(None, None).is_ok());
    assert!(staged.check(Some(&hash), Some(7)).is_ok());

    let mismatch = staged.check(Some(&other), None).unwrap_err();
    assert!(matches!(mismatch, EngineError::UploadMismatch(_)));
    assert_eq!(
        mismatch.to_string(),
        format!(
            "the upload's BLAKE3 is {}, not the `expected_blake3` {}",
            blake3::hash(b"content").to_hex(),
            blake3::hash(b"other").to_hex()
        )
    );
    let short = staged.check(Some(&hash), Some(8)).unwrap_err();
    assert_eq!(
        short.to_string(),
        "the upload is 7 bytes, not the 8 bytes of `expected_size`"
    );
}

#[test]
fn only_a_file_directly_in_the_folder_is_staged() {
    let uploads = Uploads::new("/srv/cache/uploads".into());
    assert!(uploads.is_staged("/srv/cache/uploads/a.bin".as_ref()));
    assert!(!uploads.is_staged("/srv/cache/uploads".as_ref()));
    assert!(!uploads.is_staged("/srv/cache/uploads/sub/a.bin".as_ref()));
    assert!(!uploads.is_staged("/srv/cache/uploads/..".as_ref()));
    assert!(!uploads.is_staged("/srv/cache/a.bin".as_ref()));
}

#[test]
fn the_folder_is_uploads_in_the_cache_base_the_legacy_engine_uses() {
    let config: apollo_config::Config = "[app]\ncache_dir = \"/srv/cache\"\n".parse().unwrap();
    assert_eq!(
        Uploads::from_config(&config).dir(),
        std::path::Path::new("/srv/cache/uploads")
    );
}
