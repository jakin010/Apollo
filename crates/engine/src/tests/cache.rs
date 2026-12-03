use std::sync::Arc;

use apollo_domain::{DecodedImage, Input, TaskState};
use apollo_media::DecodedImageExt;

use crate::engine::blake3_hex;
use crate::testing::{config_in, pdq_config, ppm};
use crate::{Engine, Run};

#[tokio::test]
async fn a_restart_with_the_same_config_hits_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let image = ppm(64, 64, 7);
    {
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let engine = Engine::new(Arc::new(config.clone()), storage.clone(), None).unwrap();
        let input = engine.upload(&image);
        assert_eq!(engine.classify_hash(&storage, input).await, ["known"]);
        assert_eq!(engine.cache_hits(), 0);
    }
    // The next process, with the same config: the key is the same.
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let input = engine.upload(&image);
    assert_eq!(engine.classify_hash(&storage, input).await, ["known"]);
    assert_eq!(engine.cache_hits(), 1);
}

#[tokio::test]
async fn emitted_hashes_come_back_fresh_and_from_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let toml = format!("{}emit_hashes = true\n", pdq_config(dir.path(), 1));
    let config = config_in(&dir, &toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let image = ppm(64, 64, 7);
    let (hash, quality) =
        apollo_inference::PdqHash::from_image(&DecodedImage::decode(&image, None).unwrap());
    let want = [apollo_domain::PerceptualHash {
        hash: hash.to_string(),
        quality,
        at: 0.0,
    }];

    let fresh = engine
        .classify_hash_output(&storage, engine.upload(&image))
        .await;
    assert_eq!(engine.cache_hits(), 0);
    assert_eq!(fresh.hashes, want);
    let cached = engine
        .classify_hash_output(&storage, engine.upload(&image))
        .await;
    assert_eq!(engine.cache_hits(), 1);
    assert_eq!(cached, fresh);

    // Without `emit_hashes`, another key and no hashes.
    engine
        .reload(config_in(&dir, &pdq_config(dir.path(), 1)), None)
        .await
        .unwrap();
    let plain = engine
        .classify_hash_output(&storage, engine.upload(&image))
        .await;
    assert_eq!(engine.cache_hits(), 1);
    assert!(plain.hashes.is_empty());
    assert_eq!(plain.predictions, fresh.predictions);
}

#[tokio::test]
async fn a_reload_that_changes_a_list_misses_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    let toml = pdq_config(dir.path(), 1);
    let storage;
    let engine = {
        let config = config_in(&dir, &toml);
        storage = apollo_storage::open(&config.database).await.unwrap();
        Engine::new(Arc::new(config), storage.clone(), None).unwrap()
    };
    let image = ppm(64, 64, 7);
    assert_eq!(
        engine.classify_hash(&storage, engine.upload(&image)).await,
        ["known"]
    );

    // The same config text, the list rewritten: a new key, so the image is
    // classified again, by the new list.
    let toml_other = pdq_config(dir.path(), 2);
    assert_eq!(toml_other, toml, "only the list's contents changed");
    engine.reload(config_in(&dir, &toml), None).await.unwrap();
    assert_eq!(
        engine.classify_hash(&storage, engine.upload(&image)).await,
        ["other"]
    );
    assert_eq!(engine.cache_hits(), 0);

    // Scheduling settings keep the key.
    let scheduling = toml.replace(
        "min_quality = 0\n",
        "min_quality = 0\ntimeout = 7\npriority = 3\nmax_pending = 9\nmax_concurrent = 2\n",
    );
    engine
        .reload(config_in(&dir, &scheduling), None)
        .await
        .unwrap();
    assert_eq!(
        engine.classify_hash(&storage, engine.upload(&image)).await,
        ["other"]
    );
    assert_eq!(engine.cache_hits(), 1);
}

#[tokio::test]
async fn local_paths_skip_the_url_cache() {
    let dir = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let toml = format!(
        "[limits]\nallow_local_files = true\nlocal_roots = [\"{}\"]\n{}",
        files.path().display(),
        pdq_config(dir.path(), 1)
    );
    let config = config_in(&dir, &toml);
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage.clone(), None).unwrap();
    let path = files.path().join("a.ppm");
    let url = format!("file://{}", path.display());
    let input = || {
        Input::Image(apollo_domain::Url {
            main: url.clone(),
            fallback: None,
        })
    };

    std::fs::write(&path, ppm(64, 64, 7)).unwrap();
    assert_eq!(engine.classify_hash(&storage, input()).await, ["known"]);
    let key = engine.cache_key("hash").unwrap();
    let url_hash = blake3_hex(url.as_bytes());
    assert_eq!(
        storage
            .url_cache_lookup(&url_hash, "hash", &key, 0)
            .await
            .unwrap(),
        None,
        "a local path's hint was recorded"
    );
    // The file at that path rewritten: read again, not taken for the old one.
    std::fs::write(&path, ppm(64, 64, 99)).unwrap();
    assert_eq!(engine.classify_hash(&storage, input()).await, ["known"]);
    assert_eq!(engine.cache_hits(), 0);
}

#[tokio::test]
async fn an_image_and_a_video_of_the_same_bytes_are_cached_apart() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage, None).unwrap();
    let url = |main: &str| apollo_domain::Url {
        main: main.into(),
        fallback: None,
    };
    let image = engine.item_cache_key("hash", Some(&Input::Image(url("http://h/a.gif"))));
    let video = engine.item_cache_key("hash", Some(&Input::Video(url("http://h/a.gif"))));
    let plain = engine.cache_key("hash").map(|k| k.to_string());
    assert_eq!(image, plain, "an image: the model's key");
    assert_ne!(video, image, "a video: a key of its own");
    assert_eq!(
        engine.item_cache_key("hash", None),
        plain,
        "text read from either"
    );
}

#[tokio::test]
async fn content_whose_hash_was_not_stored_is_not_cached() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, &pdq_config(dir.path(), 1));
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let failing = crate::testing::FailFinish::new(sqlite.clone(), 0);
    let hash_failures = failing.hash_failures.clone();
    let engine = Engine::new(Arc::new(config), Arc::new(failing), None).unwrap();
    let key = engine.cache_key("hash").unwrap();
    let content = blake3_hex(&ppm(64, 64, 7));
    let run = || async {
        let input = engine.upload(&ppm(64, 64, 7));
        let task = engine
            .run_to_end(&sqlite, input, Run::Models(vec!["hash".into()]))
            .await;
        assert_eq!(task.state, TaskState::Completed, "{task:?}");
        let cached = sqlite.cache_lookup(&content, "hash", &key, 0).await;
        (
            task.items[0].content_hash.clone(),
            cached.unwrap().is_some(),
        )
    };
    // A delete finds the cache entries by the hash stored with the item.
    hash_failures.store(1, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(run().await, (None, false));
    assert_eq!(run().await, (Some(content.clone()), true));
}
