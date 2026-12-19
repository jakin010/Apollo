use std::path::Path;

use apollo_config::{Config, DatabaseConfig, SqliteConfig};

/// An image model that is never loaded: an item fails before reaching it.
pub(crate) const NSFW: &str = "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"test/nsfw\"\n";

/// Redelivery every second, to a receiver at an address nothing listens on.
pub(crate) const REDELIVERY: &str =
    "[webhook]\nurl = \"http://127.0.0.1:9\"\nredelivery_secs = 1\n";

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
