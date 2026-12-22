//! Hugging Face Hub access (cached), `config.json` label parsing, and the
//! download of a repo's labels.

use std::path::{Path, PathBuf};

use hf_hub::api::sync::{Api, ApiBuilder, ApiError, ApiRepo};
use hf_hub::{Cache, Repo, RepoType};

use apollo_config::{LabelMap, LabelMapError, ModelConfig};

use crate::error::InferenceError;

/// A handle to a model repo on the Hub, backed by the local cache.
pub struct Hub {
    repo: ApiRepo,
    /// The repo's folder in the local cache.
    cache_dir: PathBuf,
    revision: String,
}

impl Hub {
    /// Open the repo named by `cfg` (at its revision), using `cache_dir` if given.
    pub(crate) fn open(
        cfg: &ModelConfig, cache_dir: Option<&Path>,
    ) -> Result<Self, InferenceError> {
        let repo = Repo::with_revision(
            cfg.repo.clone(),
            RepoType::Model,
            cfg.revision().to_string(),
        );
        Self::connect(repo, cache_dir, None, true).map_err(|e| InferenceError::Hub(e.to_string()))
    }

    /// `repo` in `cache_dir` (else hf-hub's default cache), fetched from
    /// `endpoint` (else huggingface.co, with the cached token).
    fn connect(
        repo: Repo, cache_dir: Option<&Path>, endpoint: Option<&str>, progress: bool,
    ) -> Result<Self, ApiError> {
        let mut builder = ApiBuilder::new().with_progress(progress);
        let cache = match cache_dir {
            Some(dir) => {
                builder = builder.with_cache_dir(dir.to_path_buf());
                Cache::new(dir.to_path_buf())
            }
            // Where `ApiBuilder::new()` caches.
            None => Cache::default(),
        };
        if let Some(endpoint) = endpoint {
            // The token is for huggingface.co, not a stand-in.
            builder = builder.with_endpoint(endpoint.to_string()).with_token(None);
        }
        Ok(Self::new(&builder.build()?, &cache, repo))
    }

    /// The labels of `repo`'s `config.json` at `revision`, downloading only
    /// that file into `cache_dir` (else hf-hub's default cache) from
    /// `endpoint` (else huggingface.co), unless it is cached. The weights
    /// downloaded later resolve the revision through the same cached commit.
    /// Blocking.
    pub fn download_labels(
        repo: &str, revision: &str, cache_dir: Option<&Path>, endpoint: Option<&str>,
    ) -> Result<LabelMap, LabelDownloadError> {
        let repo = Repo::with_revision(repo.to_string(), RepoType::Model, revision.to_string());
        let hub = Self::connect(repo, cache_dir, endpoint, false)?;
        let path = hub.repo.get(CONFIG)?;
        let bytes = std::fs::read(path).map_err(|e| {
            LabelDownloadError::Fetch(format!("{CONFIG} cannot be read from the cache: {e}"))
        })?;
        config_label_map(&bytes).map_err(LabelDownloadError::Labels)
    }

    /// A file of the repo `cfg` names, if it is already in the local cache (never
    /// downloads).
    pub(crate) fn cached_file(
        cfg: &ModelConfig, cache_dir: Option<&Path>, name: &str,
    ) -> Option<PathBuf> {
        let cache = match cache_dir {
            Some(dir) => Cache::new(dir.to_path_buf()),
            // Where `ApiBuilder::new()` (used by [`Self::open`]) caches.
            None => Cache::default(),
        };
        cache
            .repo(Repo::with_revision(
                cfg.repo.clone(),
                RepoType::Model,
                cfg.revision().to_string(),
            ))
            .get(name)
    }

    /// `repo` through `api`, whose cache is `cache`.
    pub(crate) fn new(api: &Api, cache: &Cache, repo: Repo) -> Self {
        Self {
            cache_dir: cache.path().join(repo.folder_name()),
            revision: repo.revision().to_string(),
            repo: api.repo(repo),
        }
    }

    /// Resolve a file in the repo to a local path, downloading if not cached.
    pub(crate) fn file(&self, name: &str) -> Result<PathBuf, InferenceError> {
        self.repo
            .get(name)
            .map_err(|e| InferenceError::Hub(format!("{name}: {e}")))
    }

    /// A file the repo may lack: `None` when the Hub answers 404 for it, or
    /// answered 404 before at the cached commit. Any other failure (network,
    /// rate limit, server error, cache I/O) is an error, so a flaky fetch never
    /// silently changes how a model loads.
    pub(crate) fn optional_file(&self, name: &str) -> Result<Option<PathBuf>, InferenceError> {
        let marker = self.missing_marker(name);
        if marker.as_ref().is_some_and(|m| m.is_file()) {
            return Ok(None);
        }
        match self.repo.get(name) {
            Ok(path) => Ok(Some(path)),
            Err(ApiError::RequestError(e)) if matches!(*e, ureq::Error::StatusCode(404)) => {
                // The commit is known only once a file of the repo was fetched.
                if let Some(marker) = marker.or_else(|| self.missing_marker(name)) {
                    record_missing(&marker);
                }
                Ok(None)
            }
            Err(e) => Err(InferenceError::Hub(format!("{name}: {e}"))),
        }
    }

    /// Where a 404 for `name` at the cached commit is recorded, as Python's
    /// `huggingface_hub` does (`.no_exist/<commit>/<name>`), so a file the repo
    /// lacks needs no fetch on the next load. hf-hub itself never records one.
    /// `None` while no commit is cached for the revision.
    fn missing_marker(&self, name: &str) -> Option<PathBuf> {
        let commit =
            std::fs::read_to_string(self.cache_dir.join("refs").join(&self.revision)).ok()?;
        let commit = commit.trim();
        (!commit.is_empty()).then(|| self.cache_dir.join(".no_exist").join(commit).join(name))
    }

    /// A file the model needs; `missing` says why the repo may lack it and
    /// is reported only when the Hub answers 404.
    pub(crate) fn required_file(
        &self, name: &str, missing: &str,
    ) -> Result<PathBuf, InferenceError> {
        self.optional_file(name)?
            .ok_or_else(|| InferenceError::Config(format!("the repo has no '{name}' ({missing})")))
    }

    /// The one weights file a model loads.
    pub(crate) const WEIGHTS: &str = "model.safetensors";

    /// Why a model may lack [`Hub::WEIGHTS`], for a folder model too.
    pub(crate) const UNSUPPORTED_WEIGHTS: &str =
        "sharded or .bin weights are not supported in this build";

    /// The model's single `model.safetensors`.
    pub(crate) fn weights(&self) -> Result<PathBuf, InferenceError> {
        self.required_file(Self::WEIGHTS, Self::UNSUPPORTED_WEIGHTS)
    }
}

/// Write the marker `missing_marker` names. A marker that cannot be written
/// only costs a fetch on the next load.
fn record_missing(marker: &Path) {
    let written = marker
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(marker, b""));
    if let Err(e) = written {
        tracing::warn!(path = %marker.display(), error = %e, "could not record a file the model repo lacks");
    }
}

/// The `id2label` of a model `config.json`, as names ordered by id. It
/// follows the rules of [`LabelMap`]: ids 0 to n-1, names distinct and not
/// blank.
pub(crate) fn labels_from_config(bytes: &[u8]) -> Result<Vec<String>, InferenceError> {
    let map = config_label_map(bytes).map_err(InferenceError::Config)?;
    Ok(map.names().to_vec())
}

/// The `id2label` of a model `config.json`, or why it has none that follows
/// the rules of [`LabelMap`].
fn config_label_map(bytes: &[u8]) -> Result<LabelMap, String> {
    LabelMap::from_model_config(bytes).map_err(config_label_error)
}

/// Why a model `config.json` has no `id2label` that follows the rules of
/// [`LabelMap`], naming the file.
pub(super) fn config_label_error(e: LabelMapError) -> String {
    match e {
        LabelMapError::NotJson(e) => format!("{CONFIG}: {e}"),
        LabelMapError::NoId2Label => format!("{CONFIG} has no id2label"),
        e => format!("{CONFIG} `id2label` {e}"),
    }
}

/// The model config file of a Hugging Face repo.
const CONFIG: &str = "config.json";

/// Why [`Hub::download_labels`] has no labels. The message names no URL and
/// no token: it is built from the kind of failure and the HTTP status only.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LabelDownloadError {
    /// The download failed; a later attempt may succeed.
    #[error("{0}")]
    Fetch(String),
    /// The repo's `config.json` has no `id2label`, or one that breaks the
    /// rules of [`LabelMap`]; the same file gives the same answer.
    #[error("{0}")]
    Labels(String),
}

impl From<ApiError> for LabelDownloadError {
    fn from(e: ApiError) -> Self {
        let why = match e {
            ApiError::RequestError(e) => match *e {
                ureq::Error::StatusCode(404) => {
                    "HTTP 404: the repo, its revision or the file does not exist".to_string()
                }
                ureq::Error::StatusCode(status @ (401 | 403)) => {
                    format!("HTTP {status}: access denied (a private or gated repo needs a token)")
                }
                ureq::Error::StatusCode(429) => "HTTP 429: rate limited by the Hub".to_string(),
                ureq::Error::StatusCode(status) => format!("HTTP {status} from the Hub"),
                ureq::Error::Timeout(_) => "the request timed out".to_string(),
                ureq::Error::HostNotFound => "the Hub's host was not found".to_string(),
                ureq::Error::ConnectionFailed => "the connection to the Hub failed".to_string(),
                ureq::Error::Io(e) => format!("the connection failed ({})", e.kind()),
                ureq::Error::Protocol(_) => "the Hub's answer is not valid HTTP".to_string(),
                ureq::Error::Tls(why) => format!("TLS failed: {why}"),
                _ => "the request failed".to_string(),
            },
            ApiError::MissingHeader(header) | ApiError::InvalidHeader(header) => {
                format!("the Hub's answer has no valid `{header}` header")
            }
            ApiError::ParseIntError(_) => "the Hub's answer has no valid file size".to_string(),
            ApiError::IoError(e) => format!("the cache failed: {e}"),
            ApiError::InvalidResume => "a partial download in the cache is corrupt".to_string(),
            ApiError::LockAcquisition(_) => {
                "another download of the file into the cache is running".to_string()
            }
            ApiError::TooManyRetries(e) => return Self::from(*e),
            // hf-hub's `native-tls` feature adds a variant.
            #[allow(unreachable_patterns)]
            _ => "the download failed".to_string(),
        };
        Self::Fetch(format!("{CONFIG}: {why}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{COMMIT, DROP_CONNECTION, FakeHub, REPO, classifier};

    const LABELS: &[u8] = br#"{"architectures":["X"],"id2label":{"1":"nsfw","0":"safe"}}"#;

    fn download(fake: &FakeHub) -> Result<LabelMap, LabelDownloadError> {
        Hub::download_labels(REPO, "main", Some(fake.cache_dir()), Some(fake.endpoint()))
    }

    fn cached_config(fake: &FakeHub) -> Option<PathBuf> {
        Hub::cached_file(&classifier("vit", ""), Some(fake.cache_dir()), CONFIG)
    }

    /// The reason a download fails with, checked to name neither the
    /// request's URL nor the server.
    fn fetch_failure(fake: &FakeHub) -> String {
        let Err(LabelDownloadError::Fetch(why)) = download(fake) else {
            panic!("the download did not fail to fetch");
        };
        for leak in [fake.endpoint(), "127.0.0.1", "/resolve/", "http", "Bearer"] {
            assert!(!why.contains(leak), "{why} contains {leak}");
        }
        why
    }

    #[test]
    fn a_label_download_fetches_only_config_json_into_the_cache() {
        let fake = FakeHub::new(&[], &[]);
        fake.serve(CONFIG, LABELS);
        fake.serve("model.safetensors", b"weights");
        fake.serve("tokenizer.json", b"{}");
        let labels = download(&fake).unwrap();
        assert_eq!(labels.names(), ["safe", "nsfw"]);
        let requests = fake.requests();
        assert!(!requests.is_empty());
        assert!(requests.iter().all(|file| file == CONFIG), "{requests:?}");
        assert_eq!(
            std::fs::read(cached_config(&fake).unwrap()).unwrap(),
            LABELS
        );
        let weights = Hub::cached_file(
            &classifier("vit", ""),
            Some(fake.cache_dir()),
            "model.safetensors",
        );
        assert!(weights.is_none());
    }

    #[test]
    fn a_label_download_records_the_commit_the_weights_later_resolve_through() {
        let fake = FakeHub::new(&[], &[]);
        fake.forget_commit();
        fake.move_to_commit("4567cdef");
        fake.forget_commit();
        fake.serve(CONFIG, LABELS);
        download(&fake).unwrap();
        let path = cached_config(&fake).unwrap();
        assert!(path.to_string_lossy().contains("4567cdef"), "{path:?}");
        fake.serve("model.safetensors", b"weights");
        let weights = fake.hub().weights().unwrap();
        assert!(
            weights.to_string_lossy().contains("4567cdef"),
            "{weights:?}"
        );
    }

    #[test]
    fn a_cached_config_json_gives_its_labels_without_a_request() {
        let fake = FakeHub::new(&[(CONFIG, LABELS)], &[(CONFIG, 500)]);
        assert_eq!(download(&fake).unwrap().len(), 2);
        assert!(fake.requests().is_empty());
    }

    #[test]
    fn a_label_download_the_hub_answers_404_for_gives_a_reason() {
        let fake = FakeHub::new(&[], &[]);
        let why = fetch_failure(&fake);
        assert!(why.starts_with("config.json: HTTP 404"), "{why}");
        assert!(cached_config(&fake).is_none());
    }

    #[test]
    fn a_label_download_that_fails_with_an_http_status_gives_a_reason_naming_it() {
        for (status, says) in [
            (500, "HTTP 500 from the Hub"),
            (503, "HTTP 503 from the Hub"),
            (429, "rate limited"),
            (401, "access denied"),
            (403, "access denied"),
        ] {
            let fake = FakeHub::new(&[], &[(CONFIG, status)]);
            let why = fetch_failure(&fake);
            assert!(why.contains(says), "{status}: {why}");
        }
    }

    #[test]
    fn a_label_download_whose_connection_drops_gives_a_reason() {
        let fake = FakeHub::new(&[], &[(CONFIG, DROP_CONNECTION)]);
        let why = fetch_failure(&fake);
        assert!(
            why.starts_with("config.json: the connection failed"),
            "{why}"
        );
    }

    #[test]
    fn a_label_download_from_a_host_that_does_not_listen_gives_a_reason() {
        let fake = FakeHub::new(&[], &[]);
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let Err(LabelDownloadError::Fetch(why)) =
            Hub::download_labels(REPO, "main", Some(fake.cache_dir()), Some(&endpoint))
        else {
            panic!("the download did not fail to fetch");
        };
        assert!(!why.contains(&endpoint), "{why}");
        assert!(why.starts_with("config.json: "), "{why}");
    }

    #[test]
    fn a_label_download_that_gets_no_answer_waits_until_the_hub_goes_away() {
        let fake = FakeHub::new(&[], &[]);
        fake.hang(CONFIG);
        let cache = tempfile::tempdir().unwrap();
        let endpoint = fake.endpoint().to_string();
        let cache_dir = cache.path().to_path_buf();
        let download = std::thread::spawn(move || {
            Hub::download_labels(REPO, "main", Some(&cache_dir), Some(&endpoint))
        });
        while fake.requests().is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!download.is_finished());
        drop(fake);
        let result = download.join().unwrap();
        assert!(
            matches!(result, Err(LabelDownloadError::Fetch(_))),
            "{result:?}"
        );
    }

    #[test]
    fn a_config_json_without_usable_labels_gives_a_labels_reason() {
        for (json, why) in [
            (r#"{"num_labels":2}"#, "config.json has no id2label"),
            (r#"{"id2label":{}}"#, "has no labels"),
            (r#"{"id2label":{"0":"a","2":"b"}}"#, "id 1 is missing"),
            (r#"{"id2label":{"0":"a","1":"a"}}"#, "the same name 'a'"),
            ("not json", "config.json: "),
        ] {
            let fake = FakeHub::new(&[], &[]);
            fake.serve(CONFIG, json.as_bytes());
            let result = download(&fake);
            let Err(LabelDownloadError::Labels(reason)) = &result else {
                panic!("{json}: {result:?}");
            };
            assert!(reason.contains(why), "{json}: {reason}");
            assert!(reason.starts_with("config.json"), "{json}: {reason}");
        }
    }

    #[test]
    fn a_fake_hub_counts_a_download_of_another_file_too() {
        let fake = FakeHub::new(&[], &[]);
        fake.serve("model.safetensors", b"weights");
        let path = fake.hub().weights().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"weights");
        assert_eq!(fake.requests(), ["model.safetensors", "model.safetensors"]);
    }

    #[test]
    fn labels_are_ordered_by_index() {
        let labels = labels_from_config(br#"{"id2label":{"1":"b","0":"a"}}"#).unwrap();
        assert_eq!(labels, ["a", "b"]);
    }

    #[test]
    fn an_id2label_that_breaks_the_label_map_rules_is_refused() {
        for (json, why) in [
            (r#"{"id2label":{"0":"a","2":"b"}}"#, "id 1 is missing"),
            (r#"{"id2label":{"0":7}}"#, "not text"),
            (r#"{"id2label":{}}"#, "has no labels"),
            (r#"{"id2label":{"0":"a","1":"a"}}"#, "the same name 'a'"),
            (r#"{"id2label":{"0":"a","1":" "}}"#, "id 1 is empty"),
            (
                r#"{"id2label":{"0":"a","01":"b"}}"#,
                "'01' is not a label id",
            ),
            (r#"{"id2label":["a"]}"#, "is not an object"),
            (r#"{"num_labels":2}"#, "has no id2label"),
            ("not json", "config.json: "),
        ] {
            let err = labels_from_config(json.as_bytes()).unwrap_err().to_string();
            assert!(err.contains(why), "{json}: {err}");
        }
    }

    #[test]
    fn a_broken_id2label_error_names_the_file_and_key() {
        let err = labels_from_config(br#"{"id2label":{"0":"a","2":"b"}}"#)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("config.json `id2label` id 1 is missing (ids run from 0 to 2)"),
            "{err}"
        );
    }

    #[test]
    fn a_cached_optional_file_is_found_without_a_fetch() {
        let fake = FakeHub::new(&[("extra.json", b"{}")], &[("extra.json", 500)]);
        let path = fake.hub().optional_file("extra.json").unwrap().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"{}");
    }

    #[test]
    fn an_optional_file_the_hub_answers_404_for_is_absent() {
        let fake = FakeHub::new(&[], &[]);
        assert!(fake.hub().optional_file("extra.json").unwrap().is_none());
    }

    #[test]
    fn an_optional_file_whose_fetch_fails_with_a_server_error_is_an_error() {
        let fake = FakeHub::new(&[], &[("extra.json", 500)]);
        let err = fake.hub().optional_file("extra.json").unwrap_err();
        assert!(matches!(err, InferenceError::Hub(_)), "{err}");
        assert!(err.to_string().contains("extra.json"), "{err}");
        assert!(err.to_string().contains("500"), "{err}");
    }

    #[test]
    fn an_optional_file_that_is_rate_limited_is_an_error() {
        let fake = FakeHub::new(&[], &[("extra.json", 429)]);
        assert!(fake.hub().optional_file("extra.json").is_err());
    }

    #[test]
    fn an_optional_file_that_is_forbidden_is_an_error() {
        let fake = FakeHub::new(&[], &[("extra.json", 403)]);
        assert!(fake.hub().optional_file("extra.json").is_err());
    }

    #[test]
    fn an_optional_file_whose_connection_drops_is_an_error() {
        let fake = FakeHub::new(&[], &[("extra.json", DROP_CONNECTION)]);
        let err = fake.hub().optional_file("extra.json").unwrap_err();
        assert!(matches!(err, InferenceError::Hub(_)), "{err}");
        assert!(err.to_string().contains("extra.json"), "{err}");
    }

    #[test]
    fn a_file_the_hub_answered_404_for_stays_absent_when_the_hub_later_fails() {
        let fake = FakeHub::new(&[], &[]);
        assert!(fake.hub().optional_file("extra.json").unwrap().is_none());
        fake.answer("extra.json", 500);
        assert!(fake.hub().optional_file("extra.json").unwrap().is_none());
        fake.answer("extra.json", DROP_CONNECTION);
        assert!(fake.hub().optional_file("extra.json").unwrap().is_none());
    }

    #[test]
    fn a_404_is_recorded_under_the_cached_commit() {
        let fake = FakeHub::new(&[], &[]);
        fake.hub().optional_file("extra.json").unwrap();
        let marker = fake.hub().missing_marker("extra.json").unwrap();
        assert!(
            marker.ends_with(format!(".no_exist/{COMMIT}/extra.json")),
            "{marker:?}"
        );
        assert!(marker.is_file());
    }

    #[test]
    fn a_404_for_one_file_says_nothing_about_another() {
        let fake = FakeHub::new(&[], &[("other.json", 500)]);
        assert!(fake.hub().optional_file("extra.json").unwrap().is_none());
        assert!(fake.hub().optional_file("other.json").is_err());
    }

    #[test]
    fn a_404_recorded_at_an_older_commit_does_not_hide_a_failed_fetch_at_a_newer_one() {
        let fake = FakeHub::new(&[], &[]);
        assert!(fake.hub().optional_file("extra.json").unwrap().is_none());
        fake.move_to_commit("4567cdef");
        fake.answer("extra.json", 503);
        assert!(fake.hub().optional_file("extra.json").is_err());
    }

    #[test]
    fn a_404_before_any_commit_is_cached_is_absent_but_not_recorded() {
        let fake = FakeHub::new(&[], &[]);
        fake.forget_commit();
        assert!(fake.hub().optional_file("extra.json").unwrap().is_none());
        assert!(fake.hub().missing_marker("extra.json").is_none());
        fake.move_to_commit(COMMIT);
        fake.answer("extra.json", 500);
        assert!(fake.hub().optional_file("extra.json").is_err());
    }

    #[test]
    fn a_required_file_the_hub_answered_404_for_stays_missing_when_the_hub_later_fails() {
        let fake = FakeHub::new(&[], &[]);
        assert!(fake.hub().weights().is_err());
        fake.answer("model.safetensors", 500);
        let err = fake.hub().weights().unwrap_err().to_string();
        assert!(err.contains("not supported"), "{err}");
    }

    #[test]
    fn weights_the_repo_lacks_are_reported_as_an_unsupported_layout() {
        let fake = FakeHub::new(&[], &[]);
        let err = fake.hub().weights().unwrap_err().to_string();
        assert!(err.contains("model.safetensors"), "{err}");
        assert!(err.contains("not supported"), "{err}");
    }

    #[test]
    fn weights_whose_fetch_fails_report_the_fetch_error_not_an_unsupported_layout() {
        let fake = FakeHub::new(&[], &[("model.safetensors", 503)]);
        let err = fake.hub().weights().unwrap_err().to_string();
        assert!(err.contains("model.safetensors"), "{err}");
        assert!(err.contains("503"), "{err}");
        assert!(!err.contains("not supported"), "{err}");
    }

    #[test]
    fn cached_weights_are_found() {
        let fake = FakeHub::new(&[("model.safetensors", b"w")], &[]);
        assert!(fake.hub().weights().unwrap().ends_with("model.safetensors"));
    }

    #[test]
    fn a_required_file_the_repo_lacks_names_the_file_and_the_reason() {
        let fake = FakeHub::new(&[], &[]);
        let err = fake
            .hub()
            .required_file("tokenizer.json", "the fast tokenizer")
            .unwrap_err()
            .to_string();
        assert!(err.contains("tokenizer.json"), "{err}");
        assert!(err.contains("the fast tokenizer"), "{err}");
    }

    #[test]
    fn a_required_file_whose_fetch_fails_reports_the_fetch_error() {
        let fake = FakeHub::new(&[], &[("tokenizer.json", 502)]);
        let err = fake
            .hub()
            .required_file("tokenizer.json", "the fast tokenizer")
            .unwrap_err()
            .to_string();
        assert!(err.contains("502"), "{err}");
        assert!(!err.contains("the fast tokenizer"), "{err}");
    }
}
