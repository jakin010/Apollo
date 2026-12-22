//! The URL fast path: a run whose every step is cached for its URL.

use std::sync::atomic::Ordering;

use apollo_domain::Input;
use apollo_domain::task::StepState;
use apollo_domain::value::{TextOutput, Value};
use apollo_storage::Fence;

use super::fixture::{
    TOKEN, TWO_VITS, blake3_hex, cached, configured, models_plan, planted, planted_value, ppm,
    prime_url, run, run_with, sr1, stored, unreachable_image,
};
use crate::runner::{RunEnd, RunServices};
use crate::testing::config::{CLASSIFY, GATED, OCR};
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_without_stop_if_takes_the_url_fast_path_without_downloading() {
    let tiny = TinyLive::new(&cached(CLASSIFY));
    let plan = configured(&tiny, "classify");
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let (input, url_hash) = unreachable_image("fast.ppm");
        prime_url(
            store.as_ref(),
            &tiny,
            "vit",
            &url_hash,
            "c0ffee",
            &planted_value(),
        )
        .await;
        let task = planted(store.as_ref(), "t-fast", &plan, input).await;

        let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

        assert_eq!(
            end.unwrap(),
            RunEnd::Done { stopped_by: None },
            "{}",
            scratch.name()
        );
        let vit = &stored(store.as_ref(), "t-fast").await["vit"];
        assert_eq!(vit.state, StepState::Done);
        assert_eq!(vit.value, Some(planted_value()));
        assert_eq!(vit.content_hash.as_deref(), Some("c0ffee"));
        assert!(vit.complete && vit.mr1.is_some());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_url_fast_path_resolves_text_read_off_a_still_by_its_hash() {
    let tiny = TinyLive::new(&cached(OCR));
    let plan = configured(&tiny, "read_and_check");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let (input, url_hash) = unreachable_image("read.ppm");
    let read = Value::Text(TextOutput::still("hello".to_string()));
    prime_url(store.as_ref(), &tiny, "ocr", &url_hash, "c0ffee", &read).await;
    let text_hash = blake3_hex(b"hello");
    store
        .cache_store(
            "t-earlier",
            &text_hash,
            "toxicity",
            &sr1(&tiny, "toxicity"),
            &planted_value(),
            Fence::Unchecked,
        )
        .await
        .unwrap();
    let task = planted(store.as_ref(), "t-read", &plan, input).await;

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    let results = stored(store.as_ref(), "t-read").await;
    assert_eq!(results["ocr"].value, Some(read));
    assert_eq!(results["tox_ocr"].value, Some(planted_value()));
    assert_eq!(
        results["tox_ocr"].content_hash.as_deref(),
        Some(text_hash.as_str())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_with_a_stop_if_never_takes_the_url_fast_path() {
    let tiny = TinyLive::new(&cached(GATED));
    let plan = configured(&tiny, "gated");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let (input, url_hash) = unreachable_image("gated.ppm");
    for label in ["first", "second"] {
        prime_url(
            store.as_ref(),
            &tiny,
            label,
            &url_hash,
            "c0ffee",
            &planted_value(),
        )
        .await;
    }
    let task = planted(store.as_ref(), "t-gated", &plan, input).await;

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    // It downloaded, which fails.
    assert!(matches!(end, Ok(RunEnd::Failed(_))), "{end:?}");
    let results = stored(store.as_ref(), "t-gated").await;
    assert_eq!(results["first"].state, StepState::Failed);
    assert!(!results.contains_key("second"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_url_fast_path_misses_when_one_step_is_not_cached() {
    let tiny = TinyLive::new(&cached(TWO_VITS));
    let plan = models_plan(&tiny, &["a", "b"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let (input, url_hash) = unreachable_image("half.ppm");
    prime_url(
        store.as_ref(),
        &tiny,
        "a",
        &url_hash,
        "c0ffee",
        &planted_value(),
    )
    .await;
    let task = planted(store.as_ref(), "t-half", &plan, input).await;

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    assert!(matches!(end, Ok(RunEnd::Failed(_))), "{end:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_local_path_never_takes_the_url_fast_path_nor_records_a_hint() {
    let files = tempfile::tempdir().unwrap();
    let toml = format!(
        "[limits]\nallow_local_files = true\nlocal_roots = [\"{}\"]\n{}",
        files.path().display(),
        cached(CLASSIFY)
    );
    let tiny = TinyLive::new(&toml);
    let plan = configured(&tiny, "classify");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let path = files.path().join("local.ppm");
    std::fs::write(&path, ppm(8, 8, 6)).unwrap();
    let main = format!("file://{}", path.display());
    let url_hash = blake3_hex(main.as_bytes());
    prime_url(
        store.as_ref(),
        &tiny,
        "vit",
        &url_hash,
        "c0ffee",
        &planted_value(),
    )
    .await;
    let input = Input::Image(apollo_domain::Url {
        main,
        fallback: None,
    });
    let task = planted(store.as_ref(), "t-local", &plan, input).await;

    let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    let vit = &stored(store.as_ref(), "t-local").await["vit"];
    assert_ne!(vit.value, Some(planted_value()));
    let hint = store
        .url_cache_lookup(&url_hash, "vit", &sr1(&tiny, "vit"), 0)
        .await
        .unwrap();
    assert_eq!(
        hint.as_deref(),
        Some("c0ffee"),
        "a local path's hint was recorded"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn content_from_the_fallback_records_no_hint_for_the_main_url() {
    let files = tempfile::tempdir().unwrap();
    let toml = format!(
        "[limits]\nallow_local_files = true\nlocal_roots = [\"{}\"]\n{}",
        files.path().display(),
        cached(CLASSIFY)
    );
    let tiny = TinyLive::new(&toml);
    let plan = configured(&tiny, "classify");
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let path = files.path().join("fallback.ppm");
    std::fs::write(&path, ppm(8, 8, 6)).unwrap();
    let (unreachable, url_hash) = unreachable_image("fallback.ppm");
    let Input::Image(main_only) = unreachable else {
        unreachable!("an image input");
    };
    let with_fallback = Input::Image(apollo_domain::Url {
        main: main_only.main.clone(),
        fallback: Some(format!("file://{}", path.display())),
    });
    let first = planted(store.as_ref(), "t-fallback", &plan, with_fallback).await;

    let end = run(store.as_ref(), &tiny, &first, Fence::Claim(TOKEN)).await;

    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    assert_eq!(
        stored(store.as_ref(), "t-fallback").await["vit"].state,
        StepState::Done
    );
    let hint = store
        .url_cache_lookup(&url_hash, "vit", &sr1(&tiny, "vit"), 0)
        .await
        .unwrap();
    assert_eq!(hint, None, "the fallback's content was recorded for main");

    // The same main URL alone: no fast path, so it downloads, which fails.
    let second = planted(store.as_ref(), "t-main", &plan, Input::Image(main_only)).await;
    let end = run(store.as_ref(), &tiny, &second, Fence::Claim(TOKEN)).await;
    assert!(matches!(end, Ok(RunEnd::Failed(_))), "{end:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_url_fast_path_counts_a_cache_hit_per_step_it_resolves() {
    let tiny = TinyLive::new(&cached(TWO_VITS));
    let plan = models_plan(&tiny, &["a", "b"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let (input, url_hash) = unreachable_image("counted.ppm");
    for label in ["a", "b"] {
        prime_url(
            store.as_ref(),
            &tiny,
            label,
            &url_hash,
            "c0ffee",
            &planted_value(),
        )
        .await;
    }
    let task = planted(store.as_ref(), "t-counted", &plan, input).await;
    let services = RunServices::default();

    let end = run_with(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN), &services).await;

    assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None });
    assert_eq!(services.metrics().cache_hits.load(Ordering::Relaxed), 2);
    assert!(services.metrics().fetch_failures.snapshot().is_empty());
}
