//! Helpers for tests, compiled for this crate's tests and with the
//! `test-util` feature (enabled only by other crates' dev-dependencies).

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

use apollo_config::ModelConfig;
use candle_core::{DType, Device};
use candle_nn::{VarBuilder, VarMap};
use candle_transformers::models::vit;
use hf_hub::api::sync::ApiBuilder;
use hf_hub::{Cache, Repo, RepoType};
use sha2::{Digest, Sha256};

use crate::model::Hub;

/// The repo of the fake Hub and of the models [`classifier`] builds.
pub const REPO: &str = "test/model";

/// The commit the fake repo's cache points `main` at.
pub const COMMIT: &str = "0123abcd";

/// The model `m` of a config whose `[models.m]` table holds `toml`.
pub fn model(toml: &str) -> ModelConfig {
    format!("[models.m]\n{toml}")
        .parse::<apollo_config::Config>()
        .unwrap()
        .models
        .remove("m")
        .unwrap()
}

/// A model of `architecture` on [`REPO`], with the settings in `toml`.
pub fn classifier(architecture: &str, toml: &str) -> ModelConfig {
    model(&format!(
        "architecture = \"{architecture}\"\nrepo = \"{REPO}\"\n{toml}"
    ))
}

/// The bytes of the safetensors file `write` saves to the path it is given,
/// such as `|path| vars.save(path).unwrap()` for a `VarMap`.
pub fn safetensors(write: impl FnOnce(&Path)) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model.safetensors");
    write(&path);
    std::fs::read(path).unwrap()
}

/// The fields of a tiny vit's `config.json`, without the closing brace.
const TINY_VIT: &str = r#"{"hidden_size": 8, "num_hidden_layers": 1, "num_attention_heads": 2,
    "intermediate_size": 16, "hidden_act": "gelu", "layer_norm_eps": 1e-12,
    "image_size": 4, "patch_size": 2, "num_channels": 3, "qkv_bias": true"#;

/// A `config.json` for a tiny vit, with `extra` fields (`, "id2label": ...`).
pub fn tiny_vit_config(extra: &str) -> Vec<u8> {
    format!("{TINY_VIT}{extra}}}").into_bytes()
}

/// The weights of a whole tiny vit whose head gives `outputs` scores.
pub fn tiny_vit_weights(outputs: usize) -> Vec<u8> {
    let config: vit::Config = serde_json::from_slice(&tiny_vit_config("")).unwrap();
    let vars = VarMap::new();
    let vb = VarBuilder::from_varmap(&vars, DType::F32, &Device::Cpu);
    vit::Model::new(&config, outputs, vb).unwrap();
    safetensors(|path| vars.save(path).unwrap())
}

fn repo() -> Repo {
    Repo::with_revision(REPO.into(), RepoType::Model, "main".into())
}

/// A Hub cache in which [`REPO`]'s `main` is at [`COMMIT`] and holds the
/// `cached` files.
pub fn cache_with(cached: &[(&str, &[u8])]) -> tempfile::TempDir {
    let cache = tempfile::tempdir().unwrap();
    Cache::new(cache.path().to_path_buf())
        .repo(repo())
        .create_ref(COMMIT)
        .unwrap();
    add_to_cache(cache.path(), cached);
    cache
}

/// Put `files` into the Hub cache `cache`, in [`REPO`]'s snapshot at
/// [`COMMIT`], as a download of them would.
pub fn add_to_cache(cache: &Path, files: &[(&str, &[u8])]) {
    let snapshot = Cache::new(cache.to_path_buf())
        .repo(repo())
        .pointer_path(COMMIT);
    std::fs::create_dir_all(&snapshot).unwrap();
    for (name, bytes) in files {
        std::fs::write(snapshot.join(name), bytes).unwrap();
    }
}

/// What the fake Hub server answers for a file.
#[derive(Clone)]
enum Answer {
    /// An HTTP status with no body, or [`DROP_CONNECTION`].
    Status(u16),
    /// The file's bytes, answered as the Hub answers a download.
    Body(Vec<u8>),
    /// Nothing: the connection stays open until the [`FakeHub`] is dropped.
    Hang,
}

/// What the fake Hub server shares with its [`FakeHub`].
#[derive(Default)]
struct Server {
    answers: Vec<(String, Answer)>,
    /// The commit a download reports.
    commit: String,
    /// The file each request asked for, in order.
    requests: Vec<String>,
    /// Connections held open by [`Answer::Hang`].
    held: Vec<TcpStream>,
}

impl Server {
    fn answer(&self, file: &str) -> Answer {
        self.answers
            .iter()
            .find(|(name, _)| name == file)
            .map_or(Answer::Status(404), |(_, answer)| answer.clone())
    }

    fn set(&mut self, name: &str, answer: Answer) {
        self.answers.retain(|(n, _)| n != name);
        self.answers.push((name.to_string(), answer));
    }

    /// Answer one request on `stream` as `server` says.
    fn serve(server: &Mutex<Self>, mut stream: TcpStream) {
        let mut reader = BufReader::new(&stream);
        let mut request_line = String::new();
        let _ = reader.read_line(&mut request_line);
        let mut range = (0, None);
        let mut line = String::new();
        while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("range")
                && let Some((start, end)) =
                    value.trim().trim_start_matches("bytes=").split_once('-')
            {
                range = (start.parse().unwrap_or(0), end.parse::<usize>().ok());
            }
            line.clear();
        }
        let path = request_line.split(' ').nth(1).unwrap_or_default();
        let file = path.rsplit('/').next().unwrap_or_default().to_string();

        let mut server = server.lock().unwrap();
        let answer = server.answer(&file);
        let commit = server.commit.clone();
        server.requests.push(file);
        match answer {
            Answer::Status(DROP_CONNECTION) => {}
            Answer::Status(status) => {
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
            Answer::Body(body) => {
                let (start, end) = range;
                let end = end.map_or(body.len(), |end| (end + 1).min(body.len()));
                let part = body.get(start..end).unwrap_or_default();
                let last = (start + part.len()).saturating_sub(1);
                let etag: String = Sha256::digest(&body)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                let _ = write!(
                    stream,
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\n\
                     Content-Range: bytes {start}-{last}/{}\r\nETag: \"{etag}\"\r\n\
                     X-Repo-Commit: {commit}\r\nConnection: close\r\n\r\n",
                    part.len(),
                    body.len(),
                );
                let _ = stream.write_all(part);
            }
            Answer::Hang => server.held.push(stream),
        }
    }
}

/// A status that makes the fake Hub close the connection without answering.
pub const DROP_CONNECTION: u16 = 0;

/// A [`Hub`] over a throwaway cache and a local stand-in for the Hub server,
/// so tests can see how loads and downloads react to a missing file, a failed
/// fetch or no answer, and which files were fetched.
pub struct FakeHub {
    hub: Hub,
    server: Arc<Mutex<Server>>,
    endpoint: String,
    cache: tempfile::TempDir,
    repo: Repo,
}

impl FakeHub {
    /// `cached` files are already in the local cache at [`COMMIT`]; a fetch of
    /// `name` in `statuses` answers that status, and of any other file 404.
    pub fn new(cached: &[(&str, &[u8])], statuses: &[(&str, u16)]) -> Self {
        let cache = cache_with(cached);
        let repo = repo();
        let hf_cache = Cache::new(cache.path().to_path_buf());

        let mut server = Server {
            commit: COMMIT.to_string(),
            ..Server::default()
        };
        for (name, status) in statuses {
            server.set(name, Answer::Status(*status));
        }
        let server = Arc::new(Mutex::new(server));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let served = Arc::clone(&server);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                Server::serve(&served, stream);
            }
        });

        let api = ApiBuilder::new()
            .with_endpoint(endpoint.clone())
            .with_cache_dir(cache.path().to_path_buf())
            .with_token(None)
            .with_progress(false)
            .with_retries(0)
            .build()
            .unwrap();
        Self {
            hub: Hub::new(&api, &hf_cache, repo.clone()),
            server,
            endpoint,
            cache,
            repo,
        }
    }

    pub fn hub(&self) -> &Hub {
        &self.hub
    }

    /// The fake server's address, to pass where a Hub endpoint is taken.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// The Hub cache the fake repo lives in, to pass where a cache folder is
    /// taken.
    pub fn cache_dir(&self) -> &Path {
        self.cache.path()
    }

    /// From now on, a fetch of `name` answers `status`.
    pub fn answer(&self, name: &str, status: u16) {
        self.server
            .lock()
            .unwrap()
            .set(name, Answer::Status(status));
    }

    /// From now on, a fetch of `name` downloads `body`, at the commit the
    /// cache points at (or [`COMMIT`]).
    pub fn serve(&self, name: &str, body: &[u8]) {
        self.server
            .lock()
            .unwrap()
            .set(name, Answer::Body(body.to_vec()));
    }

    /// From now on, a fetch of `name` gets no answer: the connection stays
    /// open until this `FakeHub` is dropped.
    pub fn hang(&self, name: &str) {
        self.server.lock().unwrap().set(name, Answer::Hang);
    }

    /// The file each request asked for, in order. A download of one file
    /// makes two requests (its size, then its bytes).
    pub fn requests(&self) -> Vec<String> {
        self.server.lock().unwrap().requests.clone()
    }

    /// Point the cached revision at `commit`, as a fetch after the branch
    /// moved does; later downloads report it too.
    pub fn move_to_commit(&self, commit: &str) {
        Cache::new(self.cache.path().to_path_buf())
            .repo(self.repo.clone())
            .create_ref(commit)
            .unwrap();
        self.server.lock().unwrap().commit = commit.to_string();
    }

    /// Remove the cached revision, as before the repo's first fetch.
    pub fn forget_commit(&self) {
        let refs = self
            .cache
            .path()
            .join(self.repo.folder_name())
            .join("refs")
            .join(self.repo.revision());
        std::fs::remove_file(refs).unwrap();
    }
}

impl Drop for FakeHub {
    /// Close the held connections, so a request that got no answer ends.
    fn drop(&mut self) {
        if let Ok(mut server) = self.server.lock() {
            server.held.clear();
        }
    }
}
