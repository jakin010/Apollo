use std::path::Path;

use apollo_config::{Config, DatabaseConfig, SqliteConfig};

/// An image model that is never loaded: an item fails before reaching it.
pub(crate) const NSFW: &str = "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"test/nsfw\"\n";

/// Redelivery every second, to a receiver at an address nothing listens on.
pub(crate) const REDELIVERY: &str =
    "[webhook]\nurl = \"http://127.0.0.1:9\"\nredelivery_secs = 1\n";

pub(crate) const PIPELINE: &str = r#"
    [models.nsfw]
    architecture = "vit"
    repo = "test/nsfw"
    [models.category]
    architecture = "siglip"
    repo = "test/siglip"
    labels = ["food", "sports"]
    trigger = { labels = [1], threshold = 0.7 }
    video_strategy = "s"
    [models.general]
    architecture = "vit"
    repo = "test/general"
    enabled = false

    [strategies.s]
    [[strategies.s.sampling]]
    step = 1
    method = "uniform"
    count = 4

    [pipelines.moderation]
    steps = [
        { model = "nsfw", order = 1, stop_if = { labels = [1], threshold = 0.85 } },
        { model = ["category"], order = 2 },
    ]
"#;

pub(crate) const LIMITED: &str = r#"
    [app]
    max_pending = 4
    [models.ocr]
    architecture = "vit"
    repo = "test/ocr"
    max_pending = 2
    [models.nsfw]
    architecture = "vit"
    repo = "test/nsfw"
"#;

/// `toml` with the database and cache directory in `dir`.
pub(crate) fn config_in(dir: &tempfile::TempDir, toml: &str) -> Config {
    // `APOLLO_TEST_METAL=0` makes test configs resolve `auto` to the CPU.
    apollo_inference::testing::AutoOnCpu::turn_on_when_metal_is_off();
    let mut config = toml.parse::<Config>().unwrap();
    config.validate().unwrap();
    config.database = DatabaseConfig {
        sqlite: Some(SqliteConfig {
            path: dir.path().join("apollo.db").to_string_lossy().into_owned(),
            ..Default::default()
        }),
        ..Default::default()
    };
    config.app.cache_dir = Some(dir.path().to_string_lossy().into_owned());
    config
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

/// Two `pdq` models, `first` and `second`, both matching any image as
/// category 1, in the pipeline `p`: `first`'s gate stops it on category
/// `gate`.
pub(crate) fn gated_pipeline(dir: &Path, gate: u32) -> String {
    let list = dir.join("list.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let model = |name: &str| {
        format!(
            "[models.{name}]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
             categories = {{ 1 = \"known\", 2 = \"other\" }}\nmax_distance = 256\nmin_quality = 0\n",
            list.display()
        )
    };
    format!(
        "{}{}[pipelines.p]\nsteps = [\n\
         {{ model = \"first\", order = 1, stop_if = {{ labels = [{gate}], threshold = 0.01 }} }},\n\
         {{ model = \"second\", order = 2 }},\n]\n",
        model("first"),
        model("second"),
    )
}
