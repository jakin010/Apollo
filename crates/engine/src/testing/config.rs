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

/// A config whose `classify` runs `other`, and that has no `vit`.
pub(crate) const WITHOUT_VIT: &str = r#"
    [models.other]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.classify.stages]]
    steps = [{ model = "other" }]
"#;

/// `classify` on the tiny vit `vit`, the tiny bert `bert` (0 = ok, 1 =
/// toxic), and the rule judge `profiles` over both, whose policy is
/// [`PROFILES_POLICY`].
pub(crate) const JUDGED: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.bert]
    architecture = "bert"
    path = "{models}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]

    [judges.profiles]
    policy = "profiles.toml"
"#;

/// The policy of [`JUDGED`], without warnings: `bert` screens the field `bio`
/// and posts, and an image needs a result of `vit`.
pub(crate) const PROFILES_POLICY: &str = r#"
    fields = ["bio"]
    roles = ["post"]

    [[screens.text.stages]]
    steps = [{ model = "bert" }]
    [screens.image]
    require = [{ model = "vit" }]

    [[tiers]]
    name = "review"
    min_severity = 30

    [[sets]]
    id = "conduct"
    kind = "multi"
    about = "content"
    [[sets.labels]]
    id = "nudity"
    definition = "Shows a naked person."
    severity = 50
    review_from = 0.5
    evidence = [{ model = "vit", label = "nsfw", trigger = 0.85 }]
    [[sets.labels]]
    id = "harassment"
    definition = "Attacks a person."
    severity = 60
    review_from = 0.6
    evidence = [{ model = "bert", label = "toxic", trigger = 0.8 }]
"#;

/// [`PROFILES_POLICY`] with `from` replaced by `to`.
pub(crate) fn policy_with(from: &str, to: &str) -> String {
    assert!(PROFILES_POLICY.contains(from), "{from}");
    PROFILES_POLICY.replace(from, to)
}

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
/// Every judge gets [`PROFILES_POLICY`], whatever file it names.
pub(crate) fn config_in(dir: &Path, models: &Path, toml: &str) -> Config {
    // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
    apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
    let toml = toml.replace(MODELS, &models.to_string_lossy());
    let mut config = toml.parse::<Config>().unwrap();
    for judge in config.judges.values_mut() {
        judge.set_policy_text(PROFILES_POLICY);
    }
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

/// `toml`, naming none of the tiny models, with the database and cache
/// directory in `dir`.
pub(crate) fn config_at(dir: &tempfile::TempDir, toml: &str) -> Config {
    config_in(dir.path(), dir.path(), toml)
}

/// A `pdq` model `hash` whose block list (in `dir`) lists `ab…ab` as
/// category `id`, with categories 1 = known and 2 = other; matching any image.
pub(crate) fn pdq_config(dir: &Path, id: u32) -> String {
    let list = dir.join("list.txt");
    std::fs::write(&list, format!("{} {id}\n", "ab".repeat(32))).unwrap();
    format!(
        "[cache]\n[models.hash]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ 1 = \"known\", 2 = \"other\" }}\nmax_distance = 256\nmin_quality = 0\n",
        list.display()
    )
}

/// A `pdq` model `hash` matching against the database list `known`
/// (categories 1 = known, 2 = other) within `max_distance` bits, scanning
/// videos with 6 uniformly sampled frames one at a time.
pub(crate) fn pdq_db_config(max_distance: u32) -> String {
    format!(
        "[cache]\n[blocklist]\npoll_secs = 3600\n\
         [models.hash]\narchitecture = \"pdq\"\nhash_source = \"database\"\nlist = \"known\"\n\
         categories = {{ 1 = \"known\", 2 = \"other\" }}\nmax_distance = {max_distance}\n\
         min_quality = 0\nmax_concurrent = 1\nvideo_strategy = \"s\"\n\
         [strategies.s]\n[[strategies.s.sampling]]\nstep = 1\nmethod = \"uniform\"\ncount = 6\n"
    )
}
