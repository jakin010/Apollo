//! Hugging Face Hub access (cached) and `config.json` label parsing.

use std::path::{Path, PathBuf};

use hf_hub::api::sync::{Api, ApiBuilder, ApiError, ApiRepo};
use hf_hub::{Cache, Repo, RepoType};

use apollo_config::{LabelMap, ModelConfig};

use crate::error::InferenceError;

/// A handle to a model repo on the Hub, backed by the local cache.
pub(crate) struct Hub {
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
        let (api, cache) = match cache_dir {
            Some(dir) => (
                ApiBuilder::new()
                    .with_cache_dir(dir.to_path_buf())
                    .build()
                    .map_err(|e| InferenceError::Hub(e.to_string()))?,
                Cache::new(dir.to_path_buf()),
            ),
            None => (
                Api::new().map_err(|e| InferenceError::Hub(e.to_string()))?,
                // Where `Api::new()` caches.
                Cache::default(),
            ),
        };
        let repo = Repo::with_revision(cfg.repo.clone(), RepoType::Model, cfg.revision.clone());
        Ok(Self::new(&api, &cache, repo))
    }

    /// A file of the repo `cfg` names, if it is already in the local cache (never
    /// downloads).
    pub(crate) fn cached_file(
        cfg: &ModelConfig, cache_dir: Option<&Path>, name: &str,
    ) -> Option<PathBuf> {
        let cache = match cache_dir {
            Some(dir) => Cache::new(dir.to_path_buf()),
            // Where `Api::new()` (used by [`Self::open`]) caches.
            None => Cache::default(),
        };
        cache
            .repo(Repo::with_revision(
                cfg.repo.clone(),
                RepoType::Model,
                cfg.revision.clone(),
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

    /// The model's single `model.safetensors`.
    pub(crate) fn weights(&self) -> Result<PathBuf, InferenceError> {
        self.required_file(
            "model.safetensors",
            "sharded or .bin weights are not supported in this build",
        )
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
    let v: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| InferenceError::Config(format!("config.json: {e}")))?;
    if v.get("id2label").is_none() {
        return Err(InferenceError::Config("config.json has no id2label".into()));
    }
    let map = LabelMap::from_json(bytes)
        .map_err(|e| InferenceError::Config(format!("config.json `id2label` {e}")))?;
    Ok(map.names().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{COMMIT, DROP_CONNECTION, FakeHub};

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
