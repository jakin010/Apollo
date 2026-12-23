use std::path::Path;
use std::time::Duration;

use apollo_config::{Config, DatabaseConfig};
use apollo_domain::model::DeviceSpec;
use tempfile::TempDir;

use crate::testing::config::config_in;

/// A one-second lease: renewed every third of a second, taken over once it
/// lapsed, by an instance in touch with the database for a second.
pub(super) const SHORT_LEASE: &str = "[database]\nlease_secs = 1\n";

/// [`SHORT_LEASE`], in time.
pub(super) const LEASE: Duration = Duration::from_secs(1);

/// The plan `classify` on the tiny vit `vit`, and the judges `profiles` and
/// `posts`, which take one task each. The tiny bert `bert`, which screens their
/// texts, takes one text at a time, so each screen is a write of its own.
pub(super) const JUDGES: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.bert]
    architecture = "bert"
    path = "{models}/bert"
    id2label = { 0 = "ok", 1 = "toxic" }
    max_concurrent = 1

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]

    [judges.profiles]
    policy = "profiles.toml"
    max_queued = 1
    [judges.posts]
    policy = "posts.toml"
    max_queued = 1
"#;

/// An instance's config: a Plan config over the fleet's tiny models (see
/// [`crate::testing::config`]), on the fleet's database, with a cache
/// directory of its own unless it is given one.
pub(super) struct NodeConfig {
    pub(super) config: Config,
    /// Its own cache directory (uploads and Hub cache), which goes when it
    /// is dropped; `None` when it was given one.
    pub(super) cache_dir: Option<TempDir>,
}

impl NodeConfig {
    /// `toml` on `database`, with the cache directory `cache_dir`, or one of
    /// its own when `None`.
    pub(super) fn new(
        toml: &str, models: &Path, database: &DatabaseConfig, cache_dir: Option<&Path>,
    ) -> Self {
        let own = match cache_dir {
            Some(_) => None,
            None => Some(tempfile::tempdir().unwrap()),
        };
        let dir = cache_dir.or(own.as_ref().map(TempDir::path)).unwrap();
        let mut config = config_in(dir, models, toml);
        // The fleet's database, with the toml's other settings (its lease).
        config.database = DatabaseConfig {
            backend: database.backend,
            sqlite: database.sqlite.clone(),
            postgres: database.postgres.clone(),
            surrealdb: database.surrealdb.clone(),
            ..config.database
        };
        // Every instance on the CPU, whatever the host has.
        config.app.device = DeviceSpec::Cpu;
        // The tests share one process, whose memory isn't any instance's.
        config.app.max_memory = "0".into();
        // The test origin listens on 127.0.0.1.
        config.limits.block_private_ips = false;
        Self {
            config,
            cache_dir: own,
        }
    }
}
