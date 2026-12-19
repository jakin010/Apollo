//! Plan configs for the new engine's tests. Their models load from the tiny
//! model folders [`TinyLive`](super::live::TinyLive) writes, which `{models}`
//! names.

use std::path::Path;

use apollo_config::{Backend, Config, DatabaseConfig, SqliteConfig};

/// Where a config names the tiny models' folder.
pub(crate) const MODELS: &str = "{models}";

/// The plan `classify`: the tiny vit `vit` (0 = normal, 1 = nsfw) on the
/// input.
pub(crate) const CLASSIFY: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]
"#;

/// The tiny vits `zeta` and `alpha` in the plan `ordered`, `zeta` first:
/// the plan's order is not its steps' names' order. `zeta` fires on both
/// labels at any score.
pub(crate) const ORDERED: &str = r#"
    [models.zeta]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    trigger = { labels = [0, 1], threshold = 0.0 }
    [models.alpha]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.ordered.stages]]
    steps = [{ model = "zeta" }]
    [[plans.ordered.stages]]
    steps = [{ model = "alpha" }]
"#;

/// The plan `gated`: the tiny vit `first`, whose label 1 at 0.01 or more
/// skips the second stage, the tiny vit `second`.
pub(crate) const GATED: &str = r#"
    [models.first]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.second]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.gated.stages]]
    steps = [{ model = "first", stop_if = { labels = [1], threshold = 0.01 } }]
    [[plans.gated.stages]]
    steps = [{ model = "second" }]
"#;

/// The plan `read_and_check`: the tiny paddleocr_vl `ocr` reads the input,
/// then the tiny bert `toxicity` (0 = ok, 1 = toxic) classifies its text as
/// step `tox_ocr`. The tiny OCR model is unsure of every token, so
/// `min_confidence = 0.0` keeps what it reads.
pub(crate) const OCR: &str = r#"
    [models.ocr]
    architecture = "paddleocr_vl"
    path = "{models}/ocr"
    max_tokens = 6
    min_confidence = 0.0
    [models.toxicity]
    architecture = "bert"
    path = "{models}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }

    [[plans.read_and_check.stages]]
    steps = [{ model = "ocr" }]
    [[plans.read_and_check.stages]]
    steps = [{ name = "tox_ocr", model = "toxicity", from = "ocr" }]
"#;

/// The plan `hash`: the pdq model `hash`, whose list names `ab…ab` as
/// category 1 (1 = known, 2 = other), matching any image.
pub(crate) const PDQ: &str = r#"
    [models.hash]
    architecture = "pdq"
    hash_list = "{models}/pdq.txt"
    categories = { 1 = "known", 2 = "other" }
    max_distance = 256
    min_quality = 0

    [[plans.hash.stages]]
    steps = [{ model = "hash" }]
"#;

/// `toml` with [`MODELS`] as `models`, and the database and cache directory
/// in `dir`. The toml's other `[database]` settings (its lease, say) stay.
pub(crate) fn config_in(dir: &Path, models: &Path, toml: &str) -> Config {
    // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
    apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
    let toml = toml.replace(MODELS, &models.to_string_lossy());
    let mut config = toml.parse::<Config>().unwrap();
    config.validate().unwrap();
    config.database = DatabaseConfig {
        backend: Backend::Sqlite,
        sqlite: Some(SqliteConfig {
            path: dir.join("apollo.db").to_string_lossy().into_owned(),
            ..Default::default()
        }),
        postgres: None,
        surrealdb: None,
        ..config.database
    };
    config.app.cache_dir = Some(dir.to_string_lossy().into_owned());
    config
}
