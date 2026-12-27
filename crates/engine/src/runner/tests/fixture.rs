//! What the runner's tests share: the claim, planting and running a task,
//! reading its stored results, the tiny images and video helpers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use apollo_config::PlanConfig;
use apollo_domain::cancel::CancelToken;
use apollo_domain::model::ModelName;
use apollo_domain::plan::{Plan, StepName};
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{RunProfile, Task, TaskKind};
use apollo_domain::value::{Classification, Prediction, Value};
use apollo_domain::{Input, MediaKind};
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use apollo_storage::testing::{PlantedLease, StorageTestExt};
use apollo_storage::{Fence, Holder, Lease, TaskSpec};

use crate::error::EngineError;
use crate::runner::cache::ContentCache;
use crate::runner::claimed_task::ClaimedTask;
use crate::runner::faults::Faults;
use crate::runner::plan_run::PlanRun;
use crate::runner::upload_source::UploadSource;
use crate::runner::{RunEnd, RunServices};
use crate::testing::config::OCR;
use crate::testing::live::TinyLive;
use crate::uploads::Uploads;

pub(super) const TOKEN: &str = "claim-1";

static HOLDER: LazyLock<Holder> = LazyLock::new(|| Holder::Main {
    name: "node-a".into(),
    process: "p1".into(),
});

/// [`lease`], as a task is stored with it.
pub(super) fn held() -> Lease<'static> {
    Lease {
        token: TOKEN,
        holder: &HOLDER,
        ttl: Duration::from_secs(60),
    }
}

pub(super) fn lease() -> PlantedLease<'static> {
    PlantedLease {
        token: TOKEN,
        node: "node-a",
        process: "p1",
        ttl: Duration::from_secs(60),
    }
}

pub(super) fn name(step: &str) -> StepName {
    step.parse().unwrap()
}

fn model(name: &str) -> ModelName {
    name.parse().unwrap()
}

/// The configured plan `name` of `tiny`, compiled.
pub(super) fn configured(tiny: &TinyLive, name: &str) -> Plan {
    tiny.live.catalog.plan(name).unwrap().unwrap()
}

/// One stage running each of `models` on the input (`models = [a, b]`).
pub(super) fn models_plan(tiny: &TinyLive, models: &[&str]) -> Plan {
    PlanConfig::from_models(models.iter().map(|m| model(m)))
        .compile("adhoc", &tiny.live.catalog.models())
        .unwrap()
        .plan
}

/// A `w`×`h` binary PPM image whose RGB bytes are `(i * 37 + seed * 101)`:
/// different seeds give the tiny models very different scores.
pub(super) fn ppm(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let mut bytes = format!("P6\n{w} {h}\n255\n").into_bytes();
    bytes.extend((0..w * h * 3).map(|i| (i * 37 + seed * 101) as u8));
    bytes
}

/// The upload folder of `tiny`'s config.
pub(super) fn uploads(tiny: &TinyLive) -> PathBuf {
    let dir = tiny.dir().join("uploads");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `bytes` staged as the upload `file` of `kind`.
pub(super) fn upload(tiny: &TinyLive, file: &str, bytes: &[u8], kind: MediaKind) -> Input {
    let path = uploads(tiny).join(file);
    std::fs::write(&path, bytes).unwrap();
    Input::Bytes { path, kind }
}

/// Stores `plan` as a revision, and a task `id` running it over `input`,
/// claimed as [`TOKEN`].
pub(super) async fn planted(
    store: &dyn Storage, id: &str, plan: &Plan, input: impl Into<TaskSpec> + Send,
) -> Task {
    planted_as(store, id, plan, input, RunProfile::Normal).await
}

/// [`planted`] with the run profile `profile`.
pub(super) async fn planted_as(
    store: &dyn Storage, id: &str, plan: &Plan, input: impl Into<TaskSpec> + Send,
    profile: RunProfile,
) -> Task {
    let bytes = serde_json::to_vec(plan).unwrap();
    let revision = blake3::hash(&bytes).to_hex().to_string();
    store.put_revision(&revision, &bytes).await.unwrap();
    let task = Task::new(id, TaskKind::Classify, revision, profile, None);
    store.create_plain(&task, input, Some(&lease())).await;
    task
}

/// Runs `task` on `tiny` under `fence`.
pub(super) async fn run(
    store: &dyn Storage, tiny: &TinyLive, task: &Task, fence: Fence<'_>,
) -> Result<RunEnd, EngineError> {
    run_with(store, tiny, task, fence, &RunServices::default()).await
}

/// [`run`] with `services`.
pub(super) async fn run_with(
    store: &dyn Storage, tiny: &TinyLive, task: &Task, fence: Fence<'_>, services: &RunServices,
) -> Result<RunEnd, EngineError> {
    run_until(store, tiny, task, fence, services, &CancelToken::new()).await
}

/// [`run_with`], which `cancel` stops.
pub(super) async fn run_until(
    store: &dyn Storage, tiny: &TinyLive, task: &Task, fence: Fence<'_>, services: &RunServices,
    cancel: &CancelToken,
) -> Result<RunEnd, EngineError> {
    let claimed = ClaimedTask::new(store, task, fence);
    let cache = ContentCache::for_task(store, &tiny.live, task, fence);
    let uploads = UploadSource::Folder(Uploads::new(uploads(tiny)));
    let faults = Faults::Stored;
    PlanRun::new(
        &claimed, &tiny.live, task, cancel, uploads, faults, services,
    )
    .with_cache(cache)
    .run()
    .await
}

/// The stored results of `task`, by step.
pub(super) async fn stored(store: &dyn Storage, task: &str) -> BTreeMap<String, Update> {
    store
        .results(task)
        .await
        .unwrap()
        .into_iter()
        .map(|(Slot::Unit { unit, step }, update)| {
            assert_eq!(unit, Unit::Part(0));
            (step.to_string(), update)
        })
        .collect()
}

pub(super) fn classification(update: &Update) -> &Classification {
    match &update.value {
        Some(Value::Classification(c)) => c,
        other => panic!("not a classification: {other:?}"),
    }
}

/// The tiny vit `first`, with `stop_if` on label 1 at `threshold`, beside
/// `other` in the first stage; then `second`, then `third`.
pub(super) fn three_stages(threshold: f32) -> String {
    let vit = |name: &str| {
        format!(
            "[models.{name}]\narchitecture = \"vit\"\npath = \"{{models}}/vit\"\n\
             id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}\n"
        )
    };
    format!(
        "{}{}{}{}\
         [[plans.p.stages]]\n\
         steps = [{{ model = \"first\", stop_if = {{ labels = [1], threshold = {threshold:?} }} }}, \
         {{ model = \"other\" }}]\n\
         [[plans.p.stages]]\nsteps = [{{ model = \"second\" }}]\n\
         [[plans.p.stages]]\nsteps = [{{ model = \"third\" }}]\n",
        vit("first"),
        vit("other"),
        vit("second"),
        vit("third"),
    )
}

pub(super) const TWO_VITS: &str = r#"
    [models.a]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.b]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
"#;

pub(super) fn write_folder(folder: &Path, files: Vec<(&'static str, Vec<u8>)>) {
    std::fs::create_dir_all(folder).unwrap();
    for (file, bytes) in files {
        std::fs::write(folder.join(file), bytes).unwrap();
    }
}

/// The tiny vit `vit` (0 = normal, 1 = nsfw) scanning with strategy `s`:
/// `model` goes into the model's table, `strategy` into the strategy's,
/// and its sampling is `sampling` (uniform over 6 frames when empty).
pub(super) fn vit_scan(model: &str, strategy: &str, sampling: &str) -> String {
    let sampling = if sampling.is_empty() {
        "[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 6\n"
    } else {
        sampling
    };
    format!(
        "[models.vit]\narchitecture = \"vit\"\npath = \"{{models}}/vit\"\n\
         id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}\nvideo_strategy = \"s\"\n{model}\n\
         [strategies.s]\n{strategy}\n{sampling}"
    )
}

/// The test clip, as an upload `file` of `tiny`.
pub(super) fn clip(tiny: &TinyLive, file: &str) -> Input {
    let dir = tempfile::tempdir().unwrap();
    let video = std::fs::read(apollo_media::testing::sample_video(dir.path())).unwrap();
    upload(tiny, file, &video, MediaKind::Video)
}

pub(super) fn scan(update: &Update) -> &apollo_domain::value::Scan {
    match &update.value {
        Some(Value::Scan(scan)) => scan,
        other => panic!("not a scan: {other:?}"),
    }
}

/// [`OCR`] with the OCR model scanning videos with strategy `s`.
pub(super) fn ocr_on_video() -> String {
    OCR.replace(
        "min_confidence = 0.0\n",
        "min_confidence = 0.0\n    video_strategy = \"s\"\n",
    )
}

/// `toml` with the content cache on.
pub(super) fn cached(toml: &str) -> String {
    format!("{toml}\n[cache]\n")
}

/// The `sr1` `label`'s values are cached under in `tiny`.
pub(super) fn sr1(tiny: &TinyLive, label: &str) -> String {
    tiny.live.workers.sr1(label).unwrap().to_string()
}

/// A classification no tiny model gives: what a test stores in the cache to
/// see it come back.
pub(super) fn planted_value() -> Value {
    Value::Classification(Classification::new(vec![Prediction::new(1, "nsfw", 0.123)]))
}

pub(super) fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// An image URL no server answers: a run that downloads it fails.
pub(super) fn unreachable_image(file: &str) -> (Input, String) {
    let main = format!("http://127.0.0.1:9/{file}");
    let url_hash = blake3_hex(main.as_bytes());
    let input = Input::Image(apollo_domain::Url {
        main,
        fallback: None,
    });
    (input, url_hash)
}

/// Stores, as if an earlier task had, that `url_hash` resolved to
/// `content` for `label`, and `value` as `label`'s value on it.
pub(super) async fn prime_url(
    store: &dyn Storage, tiny: &TinyLive, label: &str, url_hash: &str, content: &str, value: &Value,
) {
    let key = sr1(tiny, label);
    store
        .url_cache_store(
            "t-earlier",
            url_hash,
            label,
            &key,
            content,
            Fence::Unchecked,
        )
        .await
        .unwrap();
    store
        .cache_store("t-earlier", content, label, &key, value, Fence::Unchecked)
        .await
        .unwrap();
}
