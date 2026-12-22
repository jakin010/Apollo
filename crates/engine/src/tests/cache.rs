//! The content cache through the engine handle: a value is cached under
//! `(content_hash, model, sr1)`, and only a change to what the model gives
//! changes the key.

use std::collections::BTreeMap;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::value::{Classification, PerceptualHash, Value};
use apollo_domain::{DecodedImage, MediaKind, TaskState};
use apollo_media::DecodedImageExt;
use apollo_storage::dto::Update;

use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, PDQ, config_in};
use crate::testing::fixture::Fixture;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::store::Scratch;

const WAIT: Duration = Duration::from_secs(60);

/// The tiny models' folders, which a config names.
fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models in `folders`, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config
}

fn cached(toml: &str) -> String {
    format!("{toml}\n[cache]\n")
}

/// Classify of `image` under the plan `plan`; the one step's stored result
/// once the task has finished.
async fn classified(engine: &Engine, plan: &str, image: &[u8]) -> Update {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, image.to_vec())
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named(plan.into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    let id = engine.classify(submission, None).await.unwrap().id;
    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let mut results = engine.inspect().results(&id).await;
    assert_eq!(results.len(), 1, "{results:?}");
    results.remove(0).1
}

/// Images the model `label` has classified on this handle's worker.
fn classified_by(engine: &Engine, label: &str) -> u64 {
    engine
        .live()
        .workers
        .get(label)
        .unwrap()
        .snapshot()
        .classified
}

fn sr1(engine: &Engine, label: &str) -> String {
    engine.live().workers.sr1(label).unwrap().to_string()
}

fn classification(update: &Update) -> &Classification {
    match &update.value {
        Some(Value::Classification(c)) => c,
        other => panic!("not a classification: {other:?}"),
    }
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_with_the_same_config_takes_the_cached_value() {
    let folders = folders();
    let toml = cached(CLASSIFY);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let image = ppm(8, 8, 3);
        let first = {
            let engine = Fixture::engine(config(&folders, scratch, &toml), None)
                .await
                .unwrap();
            let first = classified(&engine, "classify", &image).await;
            assert!(classified_by(&engine, "vit") > 0, "{name}");
            let entry = scratch
                .store()
                .cache_lookup(&blake3_hex(&image), "vit", &sr1(&engine, "vit"), 0)
                .await
                .unwrap();
            assert_eq!(entry, first.value, "{name}: cached under its key");
            engine.inspect().idle().await;
            first
        };

        // The next process, with the same config: the key is the same.
        let engine = Fixture::engine(config(&folders, scratch, &toml), None)
            .await
            .unwrap();
        let again = classified(&engine, "classify", &image).await;
        assert_eq!(classified_by(&engine, "vit"), 0, "{name}: classified again");
        assert_eq!(again.value, first.value, "{name}");
        assert_eq!(again.content_hash, first.content_hash, "{name}");
        assert_eq!(again.mr1, first.mr1, "{name}");
        engine.inspect().idle().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn emitted_hashes_come_back_fresh_and_from_the_cache() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let toml = cached(&PDQ.replace("min_quality = 0", "min_quality = 0\nemit_hashes = true"));
    let engine = Fixture::engine(config(&folders, &scratch, &toml), None)
        .await
        .unwrap();
    let image = ppm(64, 64, 7);
    let (hash, quality) =
        apollo_inference::PdqHash::from_image(&DecodedImage::decode(&image, None).unwrap());
    let want = [PerceptualHash {
        hash: hash.to_string(),
        quality,
        at: 0.0,
    }];

    let fresh = classified(&engine, "hash", &image).await;
    let after_fresh = classified_by(&engine, "hash");
    assert!(after_fresh > 0);
    assert_eq!(classification(&fresh).hashes, want);
    let cached_value = classified(&engine, "hash", &image).await;
    assert_eq!(
        classified_by(&engine, "hash"),
        after_fresh,
        "not from the cache"
    );
    assert_eq!(cached_value.value, fresh.value);

    // Without `emit_hashes`: another key, and no hashes.
    let with_hashes = sr1(&engine, "hash");
    engine
        .reload(config(&folders, &scratch, &cached(PDQ)))
        .await
        .unwrap();
    assert_ne!(sr1(&engine, "hash"), with_hashes);
    let before = classified_by(&engine, "hash");
    let plain = classified(&engine, "hash", &image).await;
    assert!(
        classified_by(&engine, "hash") > before,
        "taken from the cache"
    );
    assert!(classification(&plain).hashes.is_empty());
    assert_eq!(
        classification(&plain).predictions,
        classification(&fresh).predictions
    );
    engine.inspect().idle().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_that_rewrites_a_list_misses_the_cache_and_scheduling_settings_keep_it() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let toml = cached(PDQ);
    let engine = Fixture::engine(config(&folders, &scratch, &toml), None)
        .await
        .unwrap();
    let image = ppm(64, 64, 7);
    let first = classified(&engine, "hash", &image).await;
    assert_eq!(classification(&first).predictions[0].name, "known");

    // The same config text, the list rewritten: a new key, so the image is
    // classified again, by the new list.
    let list = folders.models().join("pdq.txt");
    std::fs::write(&list, format!("{} 2\n", "ab".repeat(32))).unwrap();
    let old_key = sr1(&engine, "hash");
    engine
        .reload(config(&folders, &scratch, &toml))
        .await
        .unwrap();
    let new_key = sr1(&engine, "hash");
    assert_ne!(new_key, old_key);
    let other = classified(&engine, "hash", &image).await;
    assert_eq!(classification(&other).predictions[0].name, "other");

    // Scheduling settings keep the key, and the value cached under it.
    let scheduling = toml.replace(
        "min_quality = 0\n",
        "min_quality = 0\ntimeout = 7\nmax_pending = 9\nmax_concurrent = 2\n",
    );
    assert_ne!(scheduling, toml);
    engine
        .reload(config(&folders, &scratch, &scheduling))
        .await
        .unwrap();
    assert_eq!(sr1(&engine, "hash"), new_key);
    let before = classified_by(&engine, "hash");
    let again = classified(&engine, "hash", &image).await;
    assert_eq!(classified_by(&engine, "hash"), before, "classified again");
    assert_eq!(again.value, other.value);
    engine.inspect().idle().await;
}
