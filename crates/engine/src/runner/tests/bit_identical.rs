//! Every T0 family scores on the runner as on the legacy item path.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use apollo_domain::plan::Plan;
use apollo_domain::{Input, MediaKind};
use apollo_inference::testing::{
    TEXT_ARCHITECTURES, TEXT_VOCAB, text_config, text_weights, tiny_siglip_repo,
};
use apollo_storage::Fence;

use super::fixture::{
    TOKEN, configured, models_plan, planted, ppm, run, stored, upload, uploads, write_folder,
};
use crate::runner::RunEnd;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::testing::{offline_engine, wait_terminal};
use crate::{Run, Submission};

/// The tiny models of every T0 family, the plans the runner runs and the
/// pipeline the legacy item path runs. The siglip and text models sit in
/// `extra`.
fn families(extra: &Path) -> String {
    let mut toml = String::from(
        r#"
        [models.vit]
        architecture = "vit"
        path = "{models}/vit"
        id2label = { 0 = "normal", 1 = "nsfw" }
        trigger = { labels = [1], threshold = 0.4 }
        [models.ocr]
        architecture = "paddleocr_vl"
        path = "{models}/ocr"
        max_tokens = 6
        min_confidence = 0.0
        [models.toxicity]
        architecture = "bert"
        path = "{models}/bert"
        id2label = { 0 = "ok", 1 = "toxic" }
        trigger = { labels = [1], threshold = 0.01 }
        [models.hash]
        architecture = "pdq"
        hash_list = "{models}/pdq.txt"
        categories = { 1 = "known", 2 = "other" }
        max_distance = 256
        min_quality = 0

        [[plans.read_and_check.stages]]
        steps = [{ model = "ocr" }]
        [[plans.read_and_check.stages]]
        steps = [{ name = "tox_ocr", model = "toxicity", from = "ocr" }]

        [pipelines.legacy_read_and_check]
        steps = [
            { model = "ocr", order = 1 },
            { model = "toxicity", order = 2, input = "ocr" },
        ]
        "#,
    );
    let siglip = extra.join("siglip");
    write_folder(&siglip, tiny_siglip_repo());
    write!(
        toml,
        "[models.siglip]\narchitecture = \"siglip\"\npath = \"{}\"\n\
         labels = [\"nsfw\", \"safe\", \"cat\"]\nprompt_template = \"a photo of {{}}\"\n\
         score_threshold = 0.0\n",
        siglip.display()
    )
    .unwrap();
    for architecture in TEXT_ARCHITECTURES {
        let folder = extra.join(architecture);
        write_folder(
            &folder,
            vec![
                ("config.json", text_config("")),
                ("model.safetensors", text_weights(architecture, 2)),
                ("vocab.txt", TEXT_VOCAB.to_vec()),
            ],
        );
        write!(
            toml,
            "[models.text_{architecture}]\narchitecture = \"{architecture}\"\npath = \"{}\"\n\
             id2label = {{ 0 = \"ok\", 1 = \"toxic\" }}\nmax_tokens = 16\n\
             trigger = {{ labels = [1], threshold = 0.4 }}\n",
            folder.display()
        )
        .unwrap();
    }
    toml
}

/// A case of a family: its name, its input's bytes and kind, the legacy
/// run, the runner's plan, and the outputs compared, as (legacy model,
/// runner step).
type FamilyCase<'a> = (
    String,
    Vec<u8>,
    MediaKind,
    Run,
    Plan,
    Vec<(&'a str, &'a str)>,
);

/// A text of 24 words, over the 16-token window, so it is read in windows.
const LONG: &str = "hello world hello hello you hello Hello hello stop hello hello the \
                    hello cat hello hello hello sale hello hello now hello hello hello";

#[tokio::test(flavor = "multi_thread")]
async fn every_t0_family_scores_on_the_runner_as_on_the_legacy_item_path() {
    let extra = tempfile::tempdir().unwrap();
    let tiny = TinyLive::new(&families(extra.path()));
    let config = Arc::clone(&tiny.live.config);
    let legacy_store = apollo_storage::open(&config.database).await.unwrap();
    let engine = offline_engine(Arc::clone(&config), legacy_store.clone(), None).unwrap();
    let uploads = engine.ensure_upload_dir().unwrap();
    assert_eq!(uploads, self::uploads(&tiny));
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();

    let image = ppm(8, 8, 0);
    let text_image = ppm(56, 28, 0);
    let mut cases: Vec<FamilyCase<'_>> = vec![
        (
            "vit".into(),
            image.clone(),
            MediaKind::Image,
            Run::Models(vec!["vit".into()]),
            models_plan(&tiny, &["vit"]),
            vec![("vit", "vit")],
        ),
        (
            "siglip".into(),
            image.clone(),
            MediaKind::Image,
            Run::Models(vec!["siglip".into()]),
            models_plan(&tiny, &["siglip"]),
            vec![("siglip", "siglip")],
        ),
        (
            "pdq".into(),
            image.clone(),
            MediaKind::Image,
            Run::Models(vec!["hash".into()]),
            models_plan(&tiny, &["hash"]),
            vec![("hash", "hash")],
        ),
        (
            "ocr".into(),
            text_image,
            MediaKind::Image,
            Run::Pipeline("legacy_read_and_check".into()),
            configured(&tiny, "read_and_check"),
            vec![("ocr", "ocr"), ("toxicity", "tox_ocr")],
        ),
    ];
    let text_models: Vec<String> = TEXT_ARCHITECTURES
        .iter()
        .map(|a| format!("text_{a}"))
        .collect();
    for (text_model, (length, text)) in text_models
        .iter()
        .flat_map(|m| [(m, ("short", "Hello")), (m, ("long", LONG))])
    {
        cases.push((
            format!("{text_model} {length}"),
            text.as_bytes().to_vec(),
            MediaKind::Text,
            Run::Models(vec![text_model.clone()]),
            models_plan(&tiny, &[text_model]),
            vec![(text_model.as_str(), text_model.as_str())],
        ));
    }

    for (index, (case, bytes, kind, legacy_run, plan, compared)) in cases.into_iter().enumerate() {
        let legacy_path = uploads.join(format!("legacy-{index}"));
        std::fs::write(&legacy_path, &bytes).unwrap();
        let submission = Submission {
            input: Input::Bytes {
                path: legacy_path,
                kind,
            },
            run: legacy_run,
            metadata: Default::default(),
            request_id: None,
            content_hash: None,
        };
        let id = engine.submit(submission, None).await.unwrap().id;
        let legacy = wait_terminal(&legacy_store, &id).await;
        let legacy = &legacy.items[0].results;

        let input = upload(&tiny, &format!("runner-{index}"), &bytes, kind);
        let task = planted(store.as_ref(), &format!("t-{index}"), &plan, input).await;
        let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;
        assert_eq!(end.unwrap(), RunEnd::Done { stopped_by: None }, "{case}");
        let results = stored(store.as_ref(), &task.id).await;

        for (legacy_model, step) in compared {
            let old = &legacy[legacy_model];
            let new = &results[step];
            assert!(
                old.output.is_some(),
                "{case}: legacy {legacy_model}: {old:?}"
            );
            assert_eq!(new.value, old.output, "{case}: {step}");
            assert_eq!(new.triggered, old.triggered_labels, "{case}: {step}");
            assert_eq!(new.low_quality, old.low_quality, "{case}: {step}");
        }
    }
}
