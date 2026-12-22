//! The run profiles: what the calibration profile changes.

use apollo_domain::MediaKind;
use apollo_domain::task::{Basis, RunProfile, StepState};
use apollo_inference::testing::tiny_siglip_repo;
use apollo_storage::Fence;

use super::fixture::{
    TOKEN, blake3_hex, cached, classification, clip, configured, models_plan, planted, planted_as,
    planted_value, ppm, prime_url, run, scan, sr1, stored, unreachable_image, upload, vit_scan,
    write_folder,
};
use crate::runner::RunEnd;
use crate::testing::config::CLASSIFY;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;

#[tokio::test(flavor = "multi_thread")]
async fn the_calibration_profile_reads_and_writes_no_cache_entry_and_marks_its_results_dataset() {
    let tiny = TinyLive::new(&cached(CLASSIFY));
    let plan = configured(&tiny, "classify");
    let key = sr1(&tiny, "vit");
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let image = ppm(8, 8, 7);
        let content = blake3_hex(&image);
        store
            .cache_store(
                "t-earlier",
                &content,
                "vit",
                &key,
                &planted_value(),
                Fence::Unchecked,
            )
            .await
            .unwrap();
        // A primed URL too: calibration downloads, and fails here.
        let (url_input, url_hash) = unreachable_image("calibrate.ppm");
        prime_url(
            store.as_ref(),
            &tiny,
            "vit",
            &url_hash,
            &content,
            &planted_value(),
        )
        .await;

        let input = upload(&tiny, "calibrate.ppm", &image, MediaKind::Image);
        let task = planted_as(
            store.as_ref(),
            "t-calibrate",
            &plan,
            input,
            RunProfile::Calibration,
        )
        .await;
        run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
            .await
            .unwrap();
        let vit = &stored(store.as_ref(), "t-calibrate").await["vit"];
        assert_eq!(vit.state, StepState::Done, "{}", scratch.name());
        assert_ne!(vit.value, Some(planted_value()), "{}", scratch.name());
        assert_eq!(vit.basis, Some(Basis::Dataset));
        let entry = store.cache_lookup(&content, "vit", &key, 0).await.unwrap();
        assert_eq!(entry, Some(planted_value()), "calibration wrote the cache");

        let task = planted_as(
            store.as_ref(),
            "t-calibrate-url",
            &plan,
            url_input,
            RunProfile::Calibration,
        )
        .await;
        let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;
        assert!(matches!(end, Ok(RunEnd::Failed(_))), "{end:?}");

        // The normal profile on the same content takes the cached value.
        let input = upload(&tiny, "normal.ppm", &image, MediaKind::Image);
        let task = planted(store.as_ref(), "t-normal", &plan, input).await;
        run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
            .await
            .unwrap();
        let vit = &stored(store.as_ref(), "t-normal").await["vit"];
        assert_eq!(vit.value, Some(planted_value()), "{}", scratch.name());
        assert_eq!(vit.basis, None);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_calibration_profile_never_stops_a_scan_early() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let tiny = TinyLive::new(&vit_scan(
        "trigger = { labels = [1], threshold = 0.01 }",
        "early_exit = true",
        "",
    ));
    let plan = models_plan(&tiny, &["vit"]);
    for (profile, complete, samples) in [
        (RunProfile::Normal, false, 1),
        (RunProfile::Calibration, true, 6),
    ] {
        let scratch = Scratch::sqlite().await;
        let store = scratch.store();
        let input = clip(&tiny, "calibrate.mp4");
        let task = planted_as(store.as_ref(), "t-exit", &plan, input, profile).await;
        run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
            .await
            .unwrap();
        let vit = &stored(store.as_ref(), "t-exit").await["vit"];
        assert_eq!(vit.complete, complete, "{profile:?}");
        assert_eq!(scan(vit).samples.len(), samples, "{profile:?}");
        assert_eq!(vit.basis, profile.basis(), "{profile:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_calibration_profile_keeps_every_siglip_score() {
    let extra = tempfile::tempdir().unwrap();
    let siglip = extra.path().join("siglip");
    write_folder(&siglip, tiny_siglip_repo());
    let tiny = TinyLive::new(&format!(
        "[models.siglip]\narchitecture = \"siglip\"\npath = {:?}\n\
         labels = [\"nsfw\", \"safe\", \"cat\"]\nprompt_template = \"a photo of {{}}\"\n\
         score_threshold = 0.5\nmax_results = 1\n",
        siglip.display().to_string()
    ));
    let plan = models_plan(&tiny, &["siglip"]);
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    let mut kept = Vec::new();
    for (id, profile) in [
        ("t-normal", RunProfile::Normal),
        ("t-calibrate", RunProfile::Calibration),
    ] {
        // Every label of this image scores above 0.5.
        let input = upload(&tiny, &format!("{id}.ppm"), &ppm(8, 8, 0), MediaKind::Image);
        let task = planted_as(store.as_ref(), id, &plan, input, profile).await;
        run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN))
            .await
            .unwrap();
        let siglip = &stored(store.as_ref(), id).await["siglip"];
        assert_eq!(siglip.state, StepState::Done, "{profile:?}");
        kept.push(classification(siglip).predictions.clone());
    }
    let (normal, calibration) = (&kept[0], &kept[1]);
    assert_eq!(normal.len(), 1, "max_results = 1 caps the normal run");
    let mut labels: Vec<u32> = calibration.iter().map(|p| p.label).collect();
    labels.sort_unstable();
    assert_eq!(labels, [0, 1, 2], "the calibration run keeps every label");
    assert_eq!(normal[0], calibration[0]);
}
