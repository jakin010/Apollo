//! [`TinyLive`]: a [`Live`] snapshot over the tiny deterministic models.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use apollo_config::Config;
use apollo_inference::testing::{
    TEXT_VOCAB, text_config, text_weights, tiny_paddleocr_vl_repo, tiny_vit_config,
    tiny_vit_weights,
};
use tempfile::TempDir;

use super::config::config_in;
use super::recorder::RECORDER_TARGET;
use crate::error::EngineError;
use crate::ext::ConfigExt;
use crate::live::Live;
use crate::metrics::Metrics;
use crate::workers::LoadHook;
use crate::workers::WorkerEnv;

/// A [`Live`] built from a Plan config (see [`super::config`]), its new
/// workers on the tiny models: `vit` (a vit with two outputs), `bert` (a bert
/// with two outputs), `ocr` (a paddleocr_vl) and `pdq.txt` (a block list
/// naming `ab…ab` as category 1), in a temp folder. The database and cache
/// directory sit in another; both go on drop.
pub(crate) struct TinyLive {
    pub(crate) live: Live,
    dir: TempDir,
    // Dropped after `live`, whose models load from it.
    _models: TempDir,
}

impl TinyLive {
    /// Panics when the engine refuses the config.
    pub(crate) fn new(toml: &str) -> Self {
        Self::build(toml, None).unwrap_or_else(|e| panic!("building the snapshot: {e}"))
    }

    /// [`TinyLive::new`], its workers calling `hook` with their label as
    /// each load starts.
    pub(crate) fn with_load_hook(toml: &str, hook: &LoadHook) -> Self {
        Self::build(toml, Some(hook)).unwrap_or_else(|e| panic!("building the snapshot: {e}"))
    }

    /// The snapshot with webhooks on, going to the
    /// [`Recorder`](super::recorder::Recorder)'s receiver.
    pub(crate) fn with_webhooks(mut self) -> Self {
        self.live.webhook_target = Some(RECORDER_TARGET.to_string());
        self
    }

    fn build(toml: &str, load_hook: Option<&LoadHook>) -> Result<Self, EngineError> {
        let models = tempfile::tempdir().unwrap();
        write_models(models.path());
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(config_in(dir.path(), models.path(), toml));
        config.app_device()?;
        let cache_dir = PathBuf::from(dir.path());
        let env = WorkerEnv {
            cache_dir: Some(&cache_dir),
            idle_ms: &Arc::new(AtomicU64::new(config.idle_ms())),
            metrics: &Metrics::new(),
            preloaded: &Arc::default(),
            load_hook,
        };
        let (live, _) = Live::build(Arc::clone(&config), &env, None, 1)?;
        Ok(Self {
            live,
            dir,
            _models: models,
        })
    }

    /// A new snapshot of its config after `change`, which nothing validates
    /// again.
    pub(crate) fn rebuilt(&self, change: impl FnOnce(&mut Config)) -> Result<Live, EngineError> {
        Self::reloaded(&self.live, self.dir(), change)
    }

    /// The snapshot after `previous`, of its config after `change`, with the
    /// Hub cache in `cache_dir`.
    pub(crate) fn reloaded(
        previous: &Live, cache_dir: &Path, change: impl FnOnce(&mut Config),
    ) -> Result<Live, EngineError> {
        let mut config = Config::clone(&previous.config);
        change(&mut config);
        let cache_dir = PathBuf::from(cache_dir);
        let env = WorkerEnv {
            cache_dir: Some(&cache_dir),
            idle_ms: &Arc::new(AtomicU64::new(0)),
            metrics: &Metrics::new(),
            preloaded: &Arc::default(),
            load_hook: None,
        };
        let generation = previous.generation + 1;
        Live::build(Arc::new(config), &env, Some(previous), generation).map(|(live, _)| live)
    }

    /// A second snapshot of the config, with the limits now in force.
    pub(crate) fn again(&self) -> Arc<Live> {
        let mut live = self.rebuilt(|_| {}).unwrap();
        live.max_pending = self.live.max_pending;
        live.max_pending_bulk = self.live.max_pending_bulk;
        Arc::new(live)
    }

    /// Where the config's database and cache directory are.
    pub(crate) fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// The snapshot, shared as an engine holds it, and the folders it reads
    /// from, which go when the [`TinyFolders`] are dropped.
    pub(crate) fn into_shared(self) -> (Arc<Live>, TinyFolders) {
        let folders = TinyFolders {
            dir: self.dir,
            _models: self._models,
        };
        (Arc::new(self.live), folders)
    }
}

/// The folders of a [`TinyLive`] whose snapshot is shared: its database and
/// cache directory, and its models.
pub(crate) struct TinyFolders {
    dir: TempDir,
    _models: TempDir,
}

impl TinyFolders {
    pub(crate) fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// The tiny models' folder, which a config names as
    /// [`MODELS`](super::config::MODELS).
    pub(crate) fn models(&self) -> &Path {
        self._models.path()
    }
}

/// A model folder's files, by name.
type Files = Vec<(&'static str, Vec<u8>)>;

/// The tiny models' folders and the pdq block list, in `models`.
fn write_models(models: &Path) {
    let repos: [(&str, Files); 3] = [
        (
            "vit",
            vec![
                ("config.json", tiny_vit_config("")),
                ("model.safetensors", tiny_vit_weights(2)),
                ("preprocessor_config.json", b"{}".to_vec()),
            ],
        ),
        (
            "bert",
            vec![
                ("config.json", text_config("")),
                ("model.safetensors", text_weights("bert", 2)),
                ("vocab.txt", TEXT_VOCAB.to_vec()),
            ],
        ),
        ("ocr", tiny_paddleocr_vl_repo()),
    ];
    for (name, files) in repos {
        let folder = models.join(name);
        std::fs::create_dir(&folder).unwrap();
        for (file, bytes) in files {
            std::fs::write(folder.join(file), bytes).unwrap();
        }
    }
    std::fs::write(models.join("pdq.txt"), format!("{} 1\n", "ab".repeat(32))).unwrap();
}
