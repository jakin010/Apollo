//! What a step that fails is stored with, whether its fetch or its model
//! failed.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use apollo_domain::plan::Plan;
use apollo_domain::task::StepState;
use apollo_domain::{ErrorKind, Input, MediaKind, TaskError};
use apollo_inference::testing::{tiny_vit_config, tiny_vit_weights};
use apollo_storage::Fence;

use super::fixture::{
    TOKEN, configured, models_plan, planted, ppm, run, stored, upload, uploads, write_folder,
};
use crate::runner::RunEnd;
use crate::testing::config::OCR;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::workers::LoadHook;

/// The folder of a tiny vit in `dir` that gives no finite score.
fn vit_without_numbers(dir: &Path) -> PathBuf {
    let mut weights = tiny_vit_weights(2);
    let header = u64::from_le_bytes(weights[..8].try_into().unwrap()) as usize;
    // Four such bytes are an `f32` that is not a number.
    weights[8 + header..].fill(0xff);
    let folder = dir.join("nan");
    let files = vec![
        ("config.json", tiny_vit_config("")),
        ("model.safetensors", weights),
        ("preprocessor_config.json", b"{}".to_vec()),
    ];
    write_folder(&folder, files);
    folder
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_fetch_and_a_failed_step_are_stored_with_the_errors_they_had() {
    let dir = tempfile::tempdir().unwrap();
    let vit = |name: &str, path: &str| {
        format!(
            "[models.{name}]\narchitecture = \"vit\"\npath = \"{path}\"\n\
             id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}\n"
        )
    };
    let nan = vit_without_numbers(dir.path());
    let toml = format!(
        "[app]\nmax_retries = 0\n[limits]\nmax_text = \"4B\"\n{OCR}{}{}{}",
        vit("vit", "{models}/vit"),
        vit("broken", "{models}/vit"),
        vit("nan", nan.to_str().unwrap()),
    );
    let hook: LoadHook = Arc::new(|label| assert!(label != "broken", "no weights"));
    let tiny = TinyLive::with_load_hook(&toml, &hook);
    let one = |model: &str| models_plan(&tiny, &[model]);
    let image = || upload(&tiny, "ok.ppm", &ppm(8, 8, 0), MediaKind::Image);
    let missing = uploads(&tiny).join("missing.ppm");
    let elsewhere = dir.path().join("elsewhere.ppm");
    let bytes = |path: &Path| Input::Bytes {
        path: path.to_path_buf(),
        kind: MediaKind::Image,
    };
    // The run, its first step, and the error that step is stored with.
    let rows: Vec<(&str, Plan, Input, &str, ErrorKind, String)> = vec![
        (
            "fetch-broken",
            one("vit"),
            upload(&tiny, "broken.ppm", b"no image", MediaKind::Image),
            "vit",
            ErrorKind::Decode,
            "media error: could not decode the input: The image format could not be determined"
                .into(),
        ),
        (
            "fetch-audio",
            one("vit"),
            upload(&tiny, "a.mp3", b"no audio", MediaKind::Audio),
            "vit",
            ErrorKind::Decode,
            "incompatible input/model: audio inputs are not supported yet".into(),
        ),
        (
            "fetch-long-text",
            one("toxicity"),
            Input::Text("hello".into()),
            "toxicity",
            ErrorKind::Decode,
            "media error: could not decode the input: the text is 5 bytes, over the 4-byte limit \
             ([limits].max_text)"
                .into(),
        ),
        (
            "fetch-missing",
            one("vit"),
            bytes(&missing),
            "vit",
            ErrorKind::Fetch,
            format!(
                "media error: io error: reading {missing:?}: No such file or directory (os error 2)"
            ),
        ),
        (
            "fetch-elsewhere",
            one("vit"),
            bytes(&elsewhere),
            "vit",
            ErrorKind::Fetch,
            format!(
                "media error: refused: {} is not an upload this server staged",
                elsewhere.display()
            ),
        ),
        (
            "step-load",
            one("broken"),
            image(),
            "broken",
            ErrorKind::ModelUnavailable,
            "model unavailable: model load panicked: no weights".into(),
        ),
        (
            "step-nan",
            one("nan"),
            image(),
            "nan",
            ErrorKind::Inference,
            "inference error: model produced non-finite scores".into(),
        ),
        (
            "step-text",
            configured(&tiny, "read_and_check"),
            Input::Text("hey".into()),
            "ocr",
            ErrorKind::Internal,
            "incompatible input/model: model 'ocr' reads text in images; the input is text".into(),
        ),
    ];
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    for (id, plan, input, step, kind, text) in rows {
        let task = planted(store.as_ref(), id, &plan, input).await;

        let end = run(store.as_ref(), &tiny, &task, Fence::Claim(TOKEN)).await;

        let error = TaskError::new(kind, text);
        assert_eq!(end.unwrap(), RunEnd::Failed(error.clone()), "{id}");
        let results = stored(store.as_ref(), id).await;
        assert_eq!(results.len(), 1, "{id}: {results:?}");
        assert_eq!(results[step].state, StepState::Failed, "{id}");
        assert_eq!(results[step].error, Some(error), "{id}");
    }
}
