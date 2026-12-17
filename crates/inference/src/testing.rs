//! Helpers shared by this crate's tests.

#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};

use apollo_config::ModelConfig;
use hf_hub::api::sync::ApiBuilder;
use hf_hub::{Cache, Repo, RepoType};

use crate::model::Hub;

/// The repo of the fake Hub and of the models [`classifier`] builds.
pub(crate) const REPO: &str = "test/model";

/// The commit the fake repo's cache points `main` at.
pub(crate) const COMMIT: &str = "0123abcd";

/// The model `m` of a config whose `[models.m]` table holds `toml`.
pub(crate) fn model(toml: &str) -> ModelConfig {
    format!("[models.m]\n{toml}")
        .parse::<apollo_config::Config>()
        .unwrap()
        .models
        .remove("m")
        .unwrap()
}

/// A model of `architecture` on [`REPO`], with the settings in `toml`.
pub(crate) fn classifier(architecture: &str, toml: &str) -> ModelConfig {
    model(&format!(
        "architecture = \"{architecture}\"\nrepo = \"{REPO}\"\n{toml}"
    ))
}

/// The bytes of the safetensors file `write` saves to the path it is given,
/// such as `|path| vars.save(path).unwrap()` for a `VarMap`.
pub(crate) fn safetensors(write: impl FnOnce(&Path)) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model.safetensors");
    write(&path);
    std::fs::read(path).unwrap()
}

fn repo() -> Repo {
    Repo::with_revision(REPO.into(), RepoType::Model, "main".into())
}

/// A Hub cache in which [`REPO`]'s `main` is at [`COMMIT`] and holds the
/// `cached` files.
pub(crate) fn cache_with(cached: &[(&str, &[u8])]) -> tempfile::TempDir {
    let cache = tempfile::tempdir().unwrap();
    let cache_repo = Cache::new(cache.path().to_path_buf()).repo(repo());
    cache_repo.create_ref(COMMIT).unwrap();
    let snapshot = cache_repo.pointer_path(COMMIT);
    std::fs::create_dir_all(&snapshot).unwrap();
    for (name, bytes) in cached {
        std::fs::write(snapshot.join(name), bytes).unwrap();
    }
    cache
}

/// What the fake Hub server answers for a file: an HTTP status, or
/// [`DROP_CONNECTION`].
type Statuses = Arc<Mutex<Vec<(String, u16)>>>;

/// A status that makes the fake Hub close the connection without answering.
pub(crate) const DROP_CONNECTION: u16 = 0;

/// A [`Hub`] over a throwaway cache and a local stand-in for the Hub server,
/// so tests can see how loads react to a missing file or a failed fetch.
pub(crate) struct FakeHub {
    hub: Hub,
    statuses: Statuses,
    cache: tempfile::TempDir,
    repo: Repo,
}

impl FakeHub {
    /// `cached` files are already in the local cache at [`COMMIT`]; a fetch of
    /// `name` in `statuses` answers that status, and of any other file 404.
    pub(crate) fn new(cached: &[(&str, &[u8])], statuses: &[(&str, u16)]) -> Self {
        let cache = cache_with(cached);
        let repo = repo();
        let hf_cache = Cache::new(cache.path().to_path_buf());

        let statuses: Statuses = Arc::new(Mutex::new(
            statuses
                .iter()
                .map(|(n, s)| ((*n).to_string(), *s))
                .collect(),
        ));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let served = Arc::clone(&statuses);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(&stream);
                let mut request_line = String::new();
                let _ = reader.read_line(&mut request_line);
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let path = request_line.split(' ').nth(1).unwrap_or_default();
                let file = path.rsplit('/').next().unwrap_or_default();
                let status = served
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(name, _)| name == file)
                    .map_or(404, |(_, status)| *status);
                if status == DROP_CONNECTION {
                    continue;
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        });

        let api = ApiBuilder::new()
            .with_endpoint(endpoint)
            .with_cache_dir(cache.path().to_path_buf())
            .with_token(None)
            .with_progress(false)
            .with_retries(0)
            .build()
            .unwrap();
        Self {
            hub: Hub::new(&api, &hf_cache, repo.clone()),
            statuses,
            cache,
            repo,
        }
    }

    pub(crate) fn hub(&self) -> &Hub {
        &self.hub
    }

    /// From now on, a fetch of `name` answers `status`.
    pub(crate) fn answer(&self, name: &str, status: u16) {
        let mut statuses = self.statuses.lock().unwrap();
        statuses.retain(|(n, _)| n != name);
        statuses.push((name.to_string(), status));
    }

    /// Point the cached revision at `commit`, as a fetch after the branch
    /// moved does.
    pub(crate) fn move_to_commit(&self, commit: &str) {
        Cache::new(self.cache.path().to_path_buf())
            .repo(self.repo.clone())
            .create_ref(commit)
            .unwrap();
    }

    /// Remove the cached revision, as before the repo's first fetch.
    pub(crate) fn forget_commit(&self) {
        let refs = self
            .cache
            .path()
            .join(self.repo.folder_name())
            .join("refs")
            .join(self.repo.revision());
        std::fs::remove_file(refs).unwrap();
    }
}
