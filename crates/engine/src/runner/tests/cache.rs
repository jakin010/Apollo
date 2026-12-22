//! The content cache, keyed by `(content_hash, model, sr1)`.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_domain::task::{RunProfile, StepState, Task};
use apollo_domain::value::{TextOutput, Value};
use apollo_domain::{ErrorKind, Input, MediaKind};
use apollo_storage::Fence;
use apollo_storage::store::Storage;
use tracing::Level;

use super::fixture::{
    TOKEN, TWO_VITS, blake3_hex, cached, clip, configured, models_plan, ocr_on_video, planted,
    planted_as, planted_value, ppm, run, run_with, scan, sr1, stored, upload, vit_scan,
};
use crate::error::EngineError;
use crate::runner::cache::ContentCache;
use crate::runner::{RunEnd, RunServices};
use crate::testing::Logs;
use crate::testing::config::{CLASSIFY, OCR};
use crate::testing::live::TinyLive;
use crate::testing::stalled::Stalled;
use crate::testing::store::Scratch;

fn classified_by(tiny: &TinyLive, label: &str) -> u64 {
    tiny.live.workers.get(label).unwrap().snapshot().classified
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_is_cached_under_content_hash_model_and_sr1_and_a_later_run_takes_it() {
    let tiny = TinyLive::new(&cached(CLASSIFY));
    let plan = configured(&tiny, "classify");
    let key = sr1(&tiny, "vit");
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let image = ppm(8, 8, 3);
        let content = blake3_hex(&image);
        let input = upload(&tiny, "first.ppm", &image, MediaKind::Image);
        let task = planted(store.as_ref(), "t-first", &plan, input).await;
        run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
            .await
            .unwrap();
        let first = &stored(store.as_ref(), "t-first").await["vit"];
        let entry = store.cache_lookup(&content, "vit", &key, 0).await.unwrap();
        assert_eq!(entry, first.value, "{}", scratch.name());

        // The same bytes in another task: the cached value, without the model.
        store
            .cache_store(
                "t-first",
                &content,
                "vit",
                &key,
                &planted_value(),
                Fence::Unchecked,
            )
            .await
            .unwrap();
        let before = classified_by(&tiny, "vit");
        let input = upload(&tiny, "again.ppm", &image, MediaKind::Image);
        let task = planted(store.as_ref(), "t-again", &plan, input).await;
        let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;
        assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
        let again = &stored(store.as_ref(), "t-again").await["vit"];
        assert_eq!(again.state, StepState::Done, "{}", scratch.name());
        assert_eq!(again.value, Some(planted_value()), "{}", scratch.name());
        assert_eq!(again.content_hash.as_deref(), Some(content.as_str()));
        assert_eq!(again.mr1, first.mr1);
        assert!(again.complete);
        assert_eq!(classified_by(&tiny, "vit"), before, "{}", scratch.name());
        // Another sr1 is another key.
        let other = store
            .cache_lookup(&content, "vit", "sr1:other", 0)
            .await
            .unwrap();
        assert_eq!(other, None);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_cache_section_nothing_is_cached() {
    let tiny = TinyLive::new(CLASSIFY);
    let plan = configured(&tiny, "classify");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let image = ppm(8, 8, 3);
    let input = upload(&tiny, "plain.ppm", &image, MediaKind::Image);
    let task = planted(store.as_ref(), "t-plain", &plan, input).await;
    run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();
    let entry = store
        .cache_lookup(&blake3_hex(&image), "vit", &sr1(&tiny, "vit"), 0)
        .await
        .unwrap();
    assert_eq!(entry, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_whose_result_was_not_stored_is_not_cached() {
    let tiny = TinyLive::new(&cached(TWO_VITS));
    let plan = models_plan(&tiny, &["a"]);
    let scratch = Scratch::sqlite().await;
    let (stalled, gate) = Stalled::new(scratch.store());
    let store: Arc<dyn Storage> = Arc::new(stalled);
    let image = ppm(8, 8, 4);
    let input = upload(&tiny, "unstored.ppm", &image, MediaKind::Image);
    let task = planted(store.as_ref(), "t-unstored", &plan, input).await;
    gate.fail_results_of("a", 1, 1);

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    assert!(matches!(end, Err(EngineError::Storage(_))), "{end:?}");
    let entry = store
        .cache_lookup(&blake3_hex(&image), "a", &sr1(&tiny, "a"), 0)
        .await
        .unwrap();
    assert_eq!(entry, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pdq_model_whose_list_is_in_the_database_has_no_sr1_and_is_unavailable_until_the_list_loads()
 {
    let toml = "[models.hash]\narchitecture = \"pdq\"\nhash_source = \"database\"\n\
                list = \"known\"\ncategories = { 1 = \"known\" }\n[cache]\n";
    let tiny = TinyLive::new(toml);
    assert_eq!(tiny.live.workers.sr1("hash"), None);
    assert!(tiny.live.workers.mr1("hash").is_some());
    let plan = models_plan(&tiny, &["hash"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = upload(&tiny, "listed.ppm", &ppm(8, 8, 5), MediaKind::Image);
    let task = planted(store.as_ref(), "t-listed", &plan, input).await;
    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();
    // No copy of the list here: matching against nothing would read as no
    // match.
    let RunEnd::Failed(error) = &end else {
        panic!("the run didn't fail: {end:?}");
    };
    assert_eq!(error.kind, ErrorKind::ModelUnavailable, "{error:?}");
    assert!(
        error
            .message
            .contains("its blocklist 'known' hasn't loaded from the database yet"),
        "{error:?}"
    );
    let hash = &stored(store.as_ref(), "t-listed").await["hash"];
    assert_eq!(hash.state, StepState::Failed);
    assert_eq!(hash.value, None);
    assert_eq!(hash.error.as_ref(), Some(error));
    assert_eq!(store.purge_cache_before(i64::MAX).await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_taken_from_the_cache_counts_a_cache_hit_and_a_value_made_counts_none() {
    let tiny = TinyLive::new(&cached(CLASSIFY));
    let plan = configured(&tiny, "classify");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let services = RunServices::default();
    let hits = || services.metrics().cache_hits.load(Ordering::Relaxed);
    let image = ppm(8, 8, 6);

    let input = upload(&tiny, "made.ppm", &image, MediaKind::Image);
    let task = planted(store.as_ref(), "t-made", &plan, input).await;
    run_with(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN), &services)
        .await
        .unwrap();
    assert_eq!(hits(), 0);

    let input = upload(&tiny, "hit.ppm", &image, MediaKind::Image);
    let task = planted(store.as_ref(), "t-hit", &plan, input).await;
    let end = run_with(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN), &services).await;
    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    assert_eq!(hits(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn text_read_off_a_still_is_cached_by_its_own_blake3() {
    let tiny = TinyLive::new(&cached(OCR));
    let plan = configured(&tiny, "read_and_check");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let image = ppm(56, 28, 0);
    let input = upload(&tiny, "text.ppm", &image, MediaKind::Image);
    let task = planted(store.as_ref(), "t-text", &plan, input).await;
    run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();
    let results = stored(store.as_ref(), "t-text").await;
    let Some(Value::Text(text)) = &results["ocr"].value else {
        panic!("ocr gave no text");
    };
    let text_hash = blake3_hex(text.text.as_bytes());
    let tox = store
        .cache_lookup(&text_hash, "toxicity", &sr1(&tiny, "toxicity"), 0)
        .await
        .unwrap();
    assert_eq!(tox, results["tox_ocr"].value);
    let ocr = store
        .cache_lookup(&blake3_hex(&image), "ocr", &sr1(&tiny, "ocr"), 0)
        .await
        .unwrap();
    assert_eq!(ocr, results["ocr"].value);
}

#[tokio::test(flavor = "multi_thread")]
async fn ocr_text_segments_of_a_video_are_cached_under_their_own_blake3() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let toml = ocr_on_video()
        + "[strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\n\
           count = 4\n";
    let tiny = TinyLive::new(&cached(&toml));
    let plan = configured(&tiny, "read_and_check");
    let key = sr1(&tiny, "toxicity");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let task = planted(store.as_ref(), "t-seg", &plan, clip(&tiny, "seg.mp4")).await;
    run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();
    let results = stored(store.as_ref(), "t-seg").await;
    let Some(Value::Text(text)) = &results["ocr"].value else {
        panic!("ocr gave no text");
    };
    assert!(!text.parts.is_empty());
    for (part, sample) in text.parts.iter().zip(&scan(&results["tox_ocr"]).samples) {
        let entry = store
            .cache_lookup(&blake3_hex(part.text.as_bytes()), "toxicity", &key, 0)
            .await
            .unwrap();
        assert_eq!(
            entry,
            Some(Value::Classification(sample.classification.clone()))
        );
    }

    // A segment whose text is cached takes the cached classification.
    let first = blake3_hex(text.parts[0].text.as_bytes());
    store
        .cache_store(
            "t-seg",
            &first,
            "toxicity",
            &key,
            &planted_value(),
            Fence::Unchecked,
        )
        .await
        .unwrap();
    let task = planted(store.as_ref(), "t-seg2", &plan, clip(&tiny, "seg2.mp4")).await;
    run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
        .await
        .unwrap();
    let again = stored(store.as_ref(), "t-seg2").await;
    let Value::Classification(want) = planted_value() else {
        unreachable!()
    };
    assert_eq!(scan(&again["tox_ocr"]).samples[0].classification, want);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_video_scan_is_cached_apart_from_a_still_of_the_same_bytes_and_only_when_complete() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let video = std::fs::read(apollo_media::testing::sample_video(dir.path())).unwrap();
    let content = blake3_hex(&video);
    for (strategy, complete) in [("", true), ("early_exit = true", false)] {
        let tiny = TinyLive::new(&cached(&vit_scan(
            "trigger = { labels = [1], threshold = 0.01 }",
            strategy,
            "",
        )));
        let key = sr1(&tiny, "vit");
        let scratch = Scratch::sqlite().await;
        let store = scratch.store();
        let input = upload(&tiny, "same.mp4", &video, MediaKind::Video);
        let plan = models_plan(&tiny, &["vit"]);
        let task = planted(store.as_ref(), "t-same", &plan, input).await;
        run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
            .await
            .unwrap();
        let vit = &stored(store.as_ref(), "t-same").await["vit"];
        assert_eq!(vit.complete, complete, "{strategy}");
        let as_video = store
            .cache_lookup(&content, "vit", &format!("{key}:video"), 0)
            .await
            .unwrap();
        let as_still = store.cache_lookup(&content, "vit", &key, 0).await.unwrap();
        assert_eq!(as_still, None, "{strategy}");
        if complete {
            assert_eq!(as_video, vit.value, "{strategy}");
        } else {
            assert_eq!(as_video, None, "a scan that stopped early was cached");
        }
    }
}

/// The cache of `task`'s texts, under its claim.
fn texts<'a>(store: &'a dyn Storage, tiny: &'a TinyLive, task: &'a Task) -> ContentCache<'a> {
    ContentCache::for_texts(store, &tiny.live, task, Fence::Claim(TOKEN)).unwrap()
}

fn hashes<const N: usize>(texts: [&str; N]) -> [String; N] {
    texts.map(|text| blake3_hex(text.as_bytes()))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lookup_of_several_texts_gives_the_cached_ones_by_hash_in_one_store_call() {
    let tiny = TinyLive::new(&cached(OCR));
    let plan = models_plan(&tiny, &["toxicity"]);
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let (store, gate) = Stalled::new(scratch.store());
        let input = Input::Text("unread".into());
        let task = planted(&store, "t-many", &plan, input).await;
        let cache = texts(&store, &tiny, &task);
        let [a, b, missing] = hashes(["first text", "second text", "never seen"]);
        let other = Value::Classification(Default::default());
        cache.store_text("toxicity", &a, &planted_value()).await;
        cache.store_text("toxicity", &b, &other).await;

        let before = gate.calls();
        let wanted = [missing, b.clone(), a.clone(), a.clone()];
        let hits = cache.lookup_texts("toxicity", &wanted).await;
        assert_eq!(gate.calls(), before + 1, "{}", scratch.name());
        let expected = [(a.clone(), planted_value()), (b.clone(), other)];
        assert_eq!(hits, expected.into(), "{}", scratch.name());

        let hits = cache
            .lookup_texts("toxicity", std::slice::from_ref(&a))
            .await;
        assert_eq!(hits, [(a, planted_value())].into(), "{}", scratch.name());

        let before = gate.calls();
        assert!(cache.lookup_texts("toxicity", &[]).await.is_empty());
        assert_eq!(gate.calls(), before, "an empty list read the store");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_classify_of_a_text_and_the_lookup_of_texts_share_one_entry() {
    let tiny = TinyLive::new(&cached(OCR));
    let plan = models_plan(&tiny, &["toxicity"]);
    let text = |text: &str| Input::Text(text.into());
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let [classified, screened] = hashes(["hello", "world"]);

        let task = planted(store.as_ref(), "t-made", &plan, text("hello")).await;
        run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
            .await
            .unwrap();
        let made = stored(store.as_ref(), "t-made").await["toxicity"].clone();
        let cache = texts(store.as_ref(), &tiny, &task);
        let wanted = [classified.clone(), screened.clone()];
        let hits = cache.lookup_texts("toxicity", &wanted).await;
        let expected = [(classified, made.value.unwrap())];
        assert_eq!(hits, expected.into(), "{}", scratch.name());

        cache
            .store_text("toxicity", &screened, &planted_value())
            .await;
        let before = classified_by(&tiny, "toxicity");
        let services = RunServices::default();
        let task = planted(store.as_ref(), "t-hit", &plan, text("world")).await;
        run_with(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN), &services)
            .await
            .unwrap();
        let hit = &stored(store.as_ref(), "t-hit").await["toxicity"];
        assert_eq!(hit.value, Some(planted_value()), "{}", scratch.name());
        assert_eq!(services.metrics().cache_hits.load(Ordering::Relaxed), 1);
        assert_eq!(classified_by(&tiny, "toxicity"), before);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lookup_of_texts_gives_no_stale_entry() {
    let mut tiny = TinyLive::new(&cached(OCR));
    let plan = models_plan(&tiny, &["toxicity"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = Input::Text("unread".into());
    let task = planted(store.as_ref(), "t-stale", &plan, input).await;
    let wanted = hashes(["old"]);
    texts(store.as_ref(), &tiny, &task)
        .store_text("toxicity", &wanted[0], &planted_value())
        .await;
    // Ages are whole seconds: the entry is now older than 0.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    for (ttl_secs, found) in [(None, 1), (Some(3600), 1), (Some(0), 0)] {
        let config = Arc::make_mut(&mut tiny.live.config);
        config.cache.as_mut().unwrap().ttl_secs = ttl_secs;
        let cache = texts(store.as_ref(), &tiny, &task);
        let hits = cache.lookup_texts("toxicity", &wanted).await;
        assert_eq!(hits.len(), found, "{ttl_secs:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lookup_of_texts_gives_no_value_of_another_kind_and_none_for_a_model_without_an_sr1() {
    let toml = cached(OCR)
        + "[models.listed]\narchitecture = \"pdq\"\nhash_source = \"database\"\n\
           list = \"known\"\ncategories = { 1 = \"known\" }\n";
    let tiny = TinyLive::new(&toml);
    assert_eq!(tiny.live.workers.sr1("listed"), None);
    let plan = models_plan(&tiny, &["toxicity"]);
    let scratch = Scratch::sqlite().await;
    let (store, gate) = Stalled::new(scratch.store());
    let input = Input::Text("unread".into());
    let task = planted(&store, "t-kinds", &plan, input).await;
    let cache = texts(&store, &tiny, &task);
    let [text, scan, fits] = hashes(["a", "b", "c"]);
    let read = Value::Text(TextOutput::still("hello".to_string()));
    cache.store_text("toxicity", &text, &read).await;
    cache
        .store_text("toxicity", &scan, &Value::Scan(Default::default()))
        .await;
    cache.store_text("toxicity", &fits, &planted_value()).await;
    let all = [text, scan, fits.clone()];
    let hits = cache.lookup_texts("toxicity", &all).await;
    assert_eq!(hits, [(fits, planted_value())].into());

    let before = gate.calls();
    for unkeyed in ["listed", "unknown"] {
        cache.store_text(unkeyed, &all[2], &planted_value()).await;
        assert!(cache.lookup_texts(unkeyed, &all).await.is_empty());
    }
    assert_eq!(gate.calls(), before, "a model without a key was looked up");
}

#[tokio::test(flavor = "multi_thread")]
async fn texts_have_no_cache_when_it_is_off_or_the_profile_uses_none() {
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let input = || Input::Text("unread".into());
    let on = cached(OCR);
    let off = format!("{on}enabled = false\n");
    for (id, toml, profile, expected) in [
        ("t-on", on.as_str(), RunProfile::Normal, true),
        ("t-off", off.as_str(), RunProfile::Normal, false),
        ("t-none", OCR, RunProfile::Normal, false),
        ("t-profile", on.as_str(), RunProfile::Calibration, false),
    ] {
        let tiny = TinyLive::new(toml);
        let plan = models_plan(&tiny, &["toxicity"]);
        let task = planted_as(store.as_ref(), id, &plan, input(), profile).await;
        let cache = ContentCache::for_texts(store.as_ref(), &tiny.live, &task, Fence::Unchecked);
        assert_eq!(cache.is_some(), expected, "{id}");
    }
}

#[tokio::test]
async fn a_failed_lookup_of_texts_gives_no_hit_and_no_log_line_holds_a_text_or_its_hash() {
    let (logs, _guard) = Logs::capture(Level::TRACE);
    let tiny = TinyLive::new(&cached(OCR));
    let plan = models_plan(&tiny, &["toxicity"]);
    let scratch = Scratch::sqlite().await;
    let (store, gate) = Stalled::new(scratch.store());
    let input = Input::Text("unread".into());
    let task = planted(&store, "t-logs", &plan, input).await;
    let cache = texts(&store, &tiny, &task);
    let [hash] = hashes(["a private text"]);
    cache.store_text("toxicity", &hash, &planted_value()).await;
    let wanted = [hash.clone()];

    gate.fail_call("cache_lookup_many", 0, 1);
    assert!(cache.lookup_texts("toxicity", &wanted).await.is_empty());
    assert_eq!(logs.lines("cache lookup failed").len(), 1);
    assert_eq!(cache.lookup_texts("toxicity", &wanted).await.len(), 1);
    assert_eq!(logs.lines("cache read for texts").len(), 1);

    assert_eq!(logs.lines(&hash), Vec::<String>::new());
    assert_eq!(logs.lines("a private text"), Vec::<String>::new());
}
