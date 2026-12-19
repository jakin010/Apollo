use std::path::Path;
use std::sync::Arc;

use apollo_config::{HashSource, LabelMap, ModelConfig, StrategyConfig, Taxonomy};
use apollo_domain::{Architecture, Label};

use crate::arch::paddleocr_vl::PaddleOcrVl;
use crate::error::InferenceError;
use crate::model::fingerprint::{
    OUTPUT_VERSION, PDQ_OUTPUT_VERSION, PDQ_RESULT_VERSION, REVISION_VERSION, digest, numerics,
    prune, sha256_hex,
};
use crate::model::{Hub, labels_from_config};
use crate::{DeviceKind, DeviceNumerics, ModelFiles};

/// What a configured model takes, gives and depends on, read from its config.
pub trait ModelConfigExt {
    /// The size a model that reads text (`paddleocr_vl`) reads an image of
    /// `width`×`height` at: its shape kept, scaled to the model's pixel range
    /// (capped by the config's `max_pixels`), each side on its patch grid. Video
    /// frames are extracted at this size. `None` for other architectures (they
    /// take a fixed square, see
    /// [`ImageClassifier::input_size`](crate::ImageClassifier::input_size)), or
    /// when the image is too long and thin for the model.
    fn read_size(&self, width: u32, height: u32) -> Option<(u32, u32)>;

    /// The model's labels, read without loading or downloading anything, and
    /// never from a configured path: the model's `files` hold those. A vit or
    /// text model's come from the first source that is set, and only from it:
    /// inline `id2label`, then `labels_file`, then a `path` folder's
    /// `config.json` (both read into `files`), then the repo's `config.json`
    /// in the cache. A siglip model's come from `labels` or `taxonomy_file`, a
    /// `pdq` model's from `categories`. `None` when they are not known that
    /// way: the source that is set is broken, or the repo's `config.json` is
    /// not cached or has no valid `id2label`.
    fn labels(&self, files: &ModelFiles, cache_dir: Option<&Path>) -> Option<Vec<Label>>;

    /// The model's categories (`categories = { 1 = "csam" }`) as labels.
    fn category_labels(&self) -> Result<Vec<Label>, InferenceError>;

    /// The output fingerprint of the model with its `files` (as the worker loads
    /// them), its video `strategy`, on `device`: `fp<OUTPUT_VERSION>:<sha-256 hex>`. Built
    /// from the settings that change outputs only (scheduling settings —
    /// `timeout`, `priority`, ... — file paths and the strategy's name are left
    /// out), and what computes the numbers on `device`. `None` when its results aren't to
    /// be cached: a file it names couldn't be read (the model can't load), or it
    /// is a `pdq` model whose list is in the database (`hash_source =
    /// "database"`), which changes under it.
    fn output_fingerprint(
        &self, files: &ModelFiles, strategy: Option<&StrategyConfig>, device: DeviceKind,
    ) -> Option<String>;

    /// The config revision of the model with its `files` and its video `strategy`:
    /// `cfg<REVISION_VERSION>:<sha-256 hex>`, reported with each of its results
    /// so a client can tell which were given under an older config. Built from
    /// the same settings as [`Self::output_fingerprint`], and Apollo's own output
    /// version ([`OUTPUT_VERSION`]; for a `pdq` model also
    /// `PDQ_RESULT_VERSION`, not the version its cache follows), but not what
    /// computes the numbers: two
    /// instances with the same config get the same revision, whatever their
    /// device or CPU. A `pdq` model whose list is in the database has one too:
    /// its list's name is part of it (its contents change under it; a result
    /// says which versions of the list it was matched against). The weights are
    /// named by the configured `revision` as written, not the commit it
    /// resolves to: pin it to a commit for the revision to follow weight
    /// updates. `None` when a file it names couldn't be read (the model can't
    /// load, so it gives no results).
    fn config_revision(
        &self, files: &ModelFiles, strategy: Option<&StrategyConfig>,
    ) -> Option<String>;

    /// The key the model's results are cached under, with its `files`, its
    /// video `strategy` and the `numerics` of the device it runs on:
    /// `sr1:<sha-256 hex>`. The settings of [`Self::output_fingerprint`],
    /// with Apollo's output versions, but without the `trigger`: for a model
    /// with a `strategy` the labels and threshold its scan acts on
    /// ([`ModelConfig::effective_scan`], which falls back to the `trigger`)
    /// take its place. `numerics` is left out for a `pdq` model, plain
    /// integer code whatever it runs on. A `path` model's folder goes in by
    /// each file's name and BLAKE3 and the folder's labels, not its path.
    /// `None` when its results aren't to be cached: a file it names couldn't
    /// be read, a `path` model's folder isn't hashed
    /// ([`ModelFiles::read_hashed`]), or it is a `pdq` model whose list is
    /// in the database.
    fn sr1(
        &self, files: &ModelFiles, strategy: Option<&StrategyConfig>, numerics: &DeviceNumerics,
    ) -> Option<String>;

    /// The model revision reported with each result and stored with scan
    /// checkpoints: `mr1:<sha-256 hex>`. [`Self::sr1`]'s settings without
    /// `numerics`, so instances on other devices or CPUs agree on it, and
    /// with `PDQ_RESULT_VERSION` for a `pdq` model, as
    /// [`Self::config_revision`] has. A `pdq` model whose list is in the
    /// database has one, naming the list. `None` when a file it names
    /// couldn't be read, or a `path` model's folder isn't hashed.
    fn mr1(&self, files: &ModelFiles, strategy: Option<&StrategyConfig>) -> Option<String>;
}

impl ModelConfigExt for ModelConfig {
    fn read_size(&self, width: u32, height: u32) -> Option<(u32, u32)> {
        match self.architecture {
            Architecture::PaddleocrVl => {
                PaddleOcrVl::fit(width, height, PaddleOcrVl::max_pixels(self))
            }
            _ => None,
        }
    }

    fn labels(&self, files: &ModelFiles, cache_dir: Option<&Path>) -> Option<Vec<Label>> {
        match self.architecture {
            Architecture::Siglip => match self.taxonomy_file {
                Some(_) => {
                    let tax = Taxonomy::parse(files.taxonomy.as_deref()?).ok()?;
                    Some(
                        tax.children
                            .into_iter()
                            .map(|c| Label {
                                id: c.id,
                                name: c.name,
                            })
                            .collect(),
                    )
                }
                None => Some(Label::indexed(&self.labels)),
            },
            Architecture::Pdq => self.category_labels().ok(),
            // Reads text; no labels.
            Architecture::PaddleocrVl => Some(Vec::new()),
            Architecture::Vit
            | Architecture::Bert
            | Architecture::Distilbert
            | Architecture::XlmRoberta
            | Architecture::Modernbert
            | Architecture::DebertaV2 => {
                if let Some(inline) = self.inline_labels() {
                    return inline.ok().map(|map| map.labels());
                }
                if self.labels_file.is_some() || self.folder_labels_file().is_some() {
                    return files.labels.as_ref().map(LabelMap::labels);
                }
                let path = Hub::cached_file(self, cache_dir, "config.json")?;
                let bytes = std::fs::read(path).ok()?;
                let names = labels_from_config(&bytes).ok()?;
                Some(Label::indexed(&names))
            }
        }
    }

    fn category_labels(&self) -> Result<Vec<Label>, InferenceError> {
        self.categories
            .iter()
            .map(|(id, name)| {
                let id = id.parse().map_err(|_| {
                    InferenceError::Config(format!("pdq category id '{id}' is not a number"))
                })?;
                Ok(Label {
                    id,
                    name: name.clone(),
                })
            })
            .collect()
    }

    fn output_fingerprint(
        &self, files: &ModelFiles, strategy: Option<&StrategyConfig>, device: DeviceKind,
    ) -> Option<String> {
        if self.hash_source == Some(HashSource::Database) {
            return None;
        }
        let mut v = output_settings(self, files, strategy)?;
        if let Some(numerics) = numerics(self.architecture, device) {
            v.insert("numerics".into(), numerics.into());
        }
        if self.architecture == Architecture::Pdq {
            v.insert("pdq_output".into(), PDQ_OUTPUT_VERSION.into());
        }
        Some(format!("fp{OUTPUT_VERSION}:{}", digest(v)))
    }

    fn config_revision(
        &self, files: &ModelFiles, strategy: Option<&StrategyConfig>,
    ) -> Option<String> {
        let mut v = output_settings(self, files, strategy)?;
        v.insert("output".into(), OUTPUT_VERSION.into());
        if self.architecture == Architecture::Pdq {
            v.insert("pdq_output".into(), PDQ_RESULT_VERSION.into());
        }
        Some(format!("cfg{REVISION_VERSION}:{}", digest(v)))
    }

    fn sr1(
        &self, files: &ModelFiles, strategy: Option<&StrategyConfig>, numerics: &DeviceNumerics,
    ) -> Option<String> {
        self.sr1_with(files, strategy, numerics.as_str())
    }

    fn mr1(&self, files: &ModelFiles, strategy: Option<&StrategyConfig>) -> Option<String> {
        let mut v = self.scan_settings(files, strategy)?;
        if self.architecture == Architecture::Pdq {
            v.insert("pdq_output".into(), PDQ_RESULT_VERSION.into());
        }
        Some(format!("mr1:{}", digest(v)))
    }
}

/// What `sr1` and `mr1` are built from.
trait ScanSettings {
    /// [`ModelConfigExt::sr1`] with the numerics as text.
    fn sr1_with(
        &self, files: &ModelFiles, strategy: Option<&StrategyConfig>, numerics: &str,
    ) -> Option<String>;

    /// What both `sr1` and `mr1` hash: [`output_settings`] without the
    /// `trigger` (it sets only `triggered` and segments), with the labels and
    /// threshold a scan acts on when there is a `strategy` to scan with, and
    /// with [`OUTPUT_VERSION`]. A `path` model adds each folder file's name and
    /// BLAKE3 ([`ModelFiles::hashes`]) and the folder's labels, never the
    /// folder's path; `None` until its folder is hashed. Each adds what it
    /// follows on top.
    fn scan_settings(
        &self, files: &ModelFiles, strategy: Option<&StrategyConfig>,
    ) -> Option<serde_json::Map<String, serde_json::Value>>;
}

impl ScanSettings for ModelConfig {
    fn sr1_with(
        &self, files: &ModelFiles, strategy: Option<&StrategyConfig>, numerics: &str,
    ) -> Option<String> {
        if self.hash_source == Some(HashSource::Database) {
            return None;
        }
        let mut v = self.scan_settings(files, strategy)?;
        if self.architecture == Architecture::Pdq {
            v.insert("pdq_output".into(), PDQ_OUTPUT_VERSION.into());
        } else {
            v.insert("numerics".into(), numerics.into());
        }
        Some(format!("sr1:{}", digest(v)))
    }

    fn scan_settings(
        &self, files: &ModelFiles, strategy: Option<&StrategyConfig>,
    ) -> Option<serde_json::Map<String, serde_json::Value>> {
        let mut v = output_settings(self, files, strategy)?;
        v.remove("early_exit");
        if self.path.is_some() {
            // The folder by its contents, so hosts holding the same files agree.
            let hashes = files.hashes.as_ref()?;
            v.insert("files".into(), serde_json::json!(hashes));
            // Its labels under the key `labels_file` labels take.
            if self.folder_labels_file().is_some() {
                v.insert(
                    "id2label".into(),
                    serde_json::json!(files.labels.as_ref()?.names()),
                );
            }
        }
        if strategy.is_some()
            && let Some(scan) = self.effective_scan()
        {
            let scan = serde_json::json!({ "labels": scan.labels, "threshold": scan.threshold });
            v.insert("scan".into(), scan);
        }
        v.insert("output".into(), OUTPUT_VERSION.into());
        Some(v)
    }
}

/// The settings `cfg`'s outputs depend on, with its `files` (by their
/// contents) and its video `strategy`, as a JSON object without unset
/// settings: what both [`ModelConfigExt::output_fingerprint`] and
/// [`ModelConfigExt::config_revision`] hash (each adds the output versions it
/// follows).
/// Scheduling settings (`timeout`, `priority`, ...), file paths and the
/// strategy's name are left out. `None` when a file it names couldn't be
/// read, or its labels are not a valid map.
fn output_settings(
    cfg: &ModelConfig, files: &ModelFiles, strategy: Option<&StrategyConfig>,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    // Every field, so a new one can't be added without deciding whether it
    // changes outputs.
    let ModelConfig {
        architecture,
        repo,
        // Read through `revision()`, for a Hub model only.
        revision: _,
        // The folder by its contents, not its path (`sr1` and `mr1` only,
        // in `scan_settings`).
        path,
        // Where it runs; the numerics it runs with describe the device.
        device: _,
        enabled: _,
        keep_in_memory: _,
        max_concurrent,
        timeout: _,
        max_pending: _,
        priority: _,
        video_strategy: _,
        trigger,
        // Hashed by `sr1` and `mr1` only, through `effective_scan`.
        scan: _,
        labels,
        // Read through `inline_labels`.
        id2label: _,
        labels_file,
        prompt_template,
        score_threshold,
        max_results,
        taxonomy_file,
        hash_list,
        categories,
        max_distance,
        min_quality,
        match_rotations,
        // `file` is what `hash_list` covers; `database`, what `list` does.
        hash_source,
        list,
        emit_hashes,
        max_tokens,
        multi_label,
        max_pixels,
        min_confidence,
    } = cfg;
    // A file by its contents, not its path.
    let contents = |path: &Option<String>, text: &Option<Arc<str>>| match (path, text) {
        (None, _) => Some(None),
        (Some(_), Some(text)) => Some(Some(sha256_hex(text.as_bytes()))),
        (Some(_), None) => None,
    };
    let taxonomy = contents(taxonomy_file, &files.taxonomy)?;
    let hash_list = contents(hash_list, &files.hash_list)?;
    // The parsed map, whichever key gave it, so the same labels hash the
    // same; a `labels_file` that `id2label` overrides isn't read.
    let inline = cfg.inline_labels().transpose().ok()?;
    let id2label = match (&inline, labels_file) {
        (Some(inline), _) => Some(inline.names()),
        (None, Some(_)) => Some(files.labels.as_ref()?.names()),
        (None, None) => None,
    };
    let mut v = serde_json::json!({
        "architecture": architecture,
        "repo": repo,
        // `"main"` when unset, as it always was; a folder has no revision.
        "revision": path.is_none().then(|| cfg.revision()),
        // Still under its old name, `early_exit`: renaming the key would
        // change the fingerprint of every model with a trigger, and so drop
        // their cached results, for nothing.
        "early_exit": trigger,
        "labels": labels,
        "id2label": id2label,
        "prompt_template": prompt_template,
        "score_threshold": score_threshold,
        "max_results": max_results,
        "taxonomy": taxonomy,
        "hash_list": hash_list,
        // The list a `pdq` model matches against in the database (never in
        // a fingerprint: those models have none).
        "list": (*hash_source == Some(HashSource::Database))
            .then_some(list.as_ref())
            .flatten(),
        "categories": categories,
        "max_distance": max_distance,
        "min_quality": min_quality,
        "match_rotations": match_rotations,
        "emit_hashes": emit_hashes,
        "max_tokens": max_tokens,
        "multi_label": multi_label,
        "max_pixels": max_pixels,
        "min_confidence": min_confidence,
        "strategy": strategy,
        // A scan that confirms its triggers classifies whole batches before it
        // looks, so which frames it samples depends on the batch size.
        "batch": strategy.filter(|s| s.confirm > 0).map(|_| max_concurrent),
        // A `pdq` model's own output version goes in as `pdq_output`: its
        // fingerprint takes PDQ_OUTPUT_VERSION, its revision
        // PDQ_RESULT_VERSION.
    });
    // Unset settings leave no trace, so one added later keeps every
    // fingerprint and revision while it is unset.
    prune(&mut v);
    match v {
        serde_json::Value::Object(map) => Some(map),
        _ => unreachable!("built as an object"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::FileHashCache;
    use crate::testing::{REPO, cache_with, classifier, model};

    /// `extra` with `labels_file = <path>`.
    fn with_file(extra: &str, path: &Path) -> String {
        format!("{extra}labels_file = {:?}\n", path.display().to_string())
    }

    fn cache_with_config(contents: &str) -> tempfile::TempDir {
        cache_with(&[("config.json", contents.as_bytes())])
    }

    fn names(labels: Option<Vec<Label>>) -> Option<Vec<(u32, String)>> {
        labels.map(|l| l.into_iter().map(|l| (l.id, l.name)).collect())
    }

    fn pairs(names: &[&str]) -> Option<Vec<(u32, String)>> {
        Some(
            (0..)
                .zip(names)
                .map(|(id, name)| (id, (*name).to_string()))
                .collect(),
        )
    }

    const INLINE: &str = "id2label = { 1 = \"nsfw\", 0 = \"normal\" }\n";
    const REPO_CONFIG: &str = r#"{"id2label": {"0": "repo-a", "1": "repo-b"}}"#;
    const TEXT_ARCHITECTURES: [&str; 6] = [
        "vit", "bert", "distilbert", "xlm_roberta", "modernbert", "deberta_v2",
    ];

    #[test]
    fn a_device_changes_neither_the_fingerprint_nor_the_config_revision() {
        for arch in TEXT_ARCHITECTURES {
            let plain = classifier(arch, "");
            let files = ModelFiles::read(&plain);
            assert!(plain.config_revision(&files, None).is_some(), "{arch}");
            for device in ["auto", "cpu", "metal:1", "cuda"] {
                let placed = classifier(arch, &format!("device = \"{device}\"\n"));
                assert_eq!(
                    placed.output_fingerprint(&files, None, DeviceKind::Cpu),
                    plain.output_fingerprint(&files, None, DeviceKind::Cpu),
                    "{arch} {device}"
                );
                assert_eq!(
                    placed.config_revision(&files, None),
                    plain.config_revision(&files, None),
                    "{arch} {device}"
                );
            }
        }
    }

    #[test]
    fn a_scan_changes_neither_the_fingerprint_nor_the_config_revision() {
        for arch in TEXT_ARCHITECTURES {
            let plain = classifier(arch, "trigger = { labels = [1] }\n");
            let files = ModelFiles::read(&plain);
            assert!(plain.config_revision(&files, None).is_some(), "{arch}");
            let scanned = classifier(
                arch,
                "trigger = { labels = [1] }\nscan = { labels = [0, 1], threshold = 0.4 }\n",
            );
            assert_eq!(
                scanned.output_fingerprint(&files, None, DeviceKind::Cpu),
                plain.output_fingerprint(&files, None, DeviceKind::Cpu),
                "{arch}"
            );
            assert_eq!(
                scanned.config_revision(&files, None),
                plain.config_revision(&files, None),
                "{arch}"
            );
        }
    }

    #[test]
    fn inline_id2label_gives_the_labels_with_an_empty_cache() {
        let empty = tempfile::tempdir().unwrap();
        for arch in TEXT_ARCHITECTURES {
            let cfg = classifier(arch, INLINE);
            let files = ModelFiles::read(&cfg);
            assert_eq!(
                names(cfg.labels(&files, Some(empty.path()))),
                pairs(&["normal", "nsfw"]),
                "{arch}"
            );
        }
    }

    #[test]
    fn a_labels_file_in_either_shape_gives_its_labels_with_an_empty_cache() {
        let empty = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labels.json");
        for json in [
            r#"{"1": "nsfw", "0": "normal"}"#,
            r#"{"id2label": {"0": "normal", "1": "nsfw"}, "hidden_size": 768}"#,
        ] {
            std::fs::write(&path, json).unwrap();
            let cfg = classifier("vit", &with_file("", &path));
            let files = ModelFiles::read(&cfg);
            assert_eq!(
                names(cfg.labels(&files, Some(empty.path()))),
                pairs(&["normal", "nsfw"]),
                "{json}"
            );
        }
    }

    #[test]
    fn inline_id2label_wins_over_a_labels_file_and_the_repo_whatever_the_file_holds() {
        let cache = cache_with_config(REPO_CONFIG);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labels.json");
        let cfg = classifier("vit", &with_file(INLINE, &path));
        for contents in [
            None,
            Some("not json"),
            Some(r#"{"0": "a", "2": "b"}"#),
            Some(r#"{"0": "file-a", "1": "file-b"}"#),
        ] {
            if let Some(text) = contents {
                std::fs::write(&path, text).unwrap();
            }
            let files = ModelFiles::read(&cfg);
            assert_eq!(
                names(cfg.labels(&files, Some(cache.path()))),
                pairs(&["normal", "nsfw"]),
                "{contents:?}"
            );
        }
    }

    #[test]
    fn a_labels_file_wins_over_the_repo_config() {
        let cache = cache_with_config(REPO_CONFIG);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labels.json");
        std::fs::write(&path, r#"{"0": "file-a", "1": "file-b", "2": "file-c"}"#).unwrap();
        let cfg = classifier("bert", &with_file("", &path));
        let files = ModelFiles::read(&cfg);
        assert_eq!(
            names(cfg.labels(&files, Some(cache.path()))),
            pairs(&["file-a", "file-b", "file-c"])
        );
    }

    #[test]
    fn a_broken_labels_file_leaves_the_labels_not_known_without_falling_back_to_the_repo() {
        let cache = cache_with_config(REPO_CONFIG);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labels.json");
        let cfg = classifier("vit", &with_file("", &path));
        for contents in [None, Some("not json"), Some(r#"{"0": "a", "2": "b"}"#)] {
            if let Some(text) = contents {
                std::fs::write(&path, text).unwrap();
            }
            let files = ModelFiles::read(&cfg);
            assert_eq!(cfg.labels(&files, Some(cache.path())), None, "{contents:?}");
        }
    }

    #[test]
    fn a_broken_inline_id2label_leaves_the_labels_not_known_without_falling_back() {
        let cache = cache_with_config(REPO_CONFIG);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labels.json");
        std::fs::write(&path, r#"{"0": "file-a"}"#).unwrap();
        let broken = "id2label = { 0 = \"a\", 2 = \"b\" }\n";
        for cfg in [
            classifier("vit", broken),
            classifier("vit", &with_file(broken, &path)),
        ] {
            let files = ModelFiles::read(&cfg);
            assert_eq!(cfg.labels(&files, Some(cache.path())), None);
        }
    }

    #[test]
    fn without_either_key_the_labels_come_from_the_cached_repo_config() {
        let cache = cache_with_config(REPO_CONFIG);
        for arch in TEXT_ARCHITECTURES {
            let cfg = classifier(arch, "");
            assert_eq!(
                names(cfg.labels(&ModelFiles::default(), Some(cache.path()))),
                pairs(&["repo-a", "repo-b"]),
                "{arch}"
            );
        }
    }

    #[test]
    fn without_either_key_and_nothing_cached_the_labels_are_not_known() {
        let empty = tempfile::tempdir().unwrap();
        let cfg = classifier("vit", "");
        assert_eq!(cfg.labels(&ModelFiles::default(), Some(empty.path())), None);
    }

    #[test]
    fn a_repo_config_whose_id2label_breaks_the_rules_leaves_the_labels_not_known() {
        for json in [
            r#"{"id2label": {}}"#,
            r#"{"id2label": {"0": "a", "2": "c"}}"#,
            r#"{"id2label": {"0": "a", "1": "a"}}"#,
            r#"{"id2label": {"0": "a", "1": ""}}"#,
            r#"{"id2label": {"0": 1}}"#,
            r#"{"num_labels": 2}"#,
            r#"{"0": "a", "1": "b"}"#,
            "not json",
        ] {
            let cache = cache_with_config(json);
            let cfg = classifier("vit", "");
            assert_eq!(
                cfg.labels(&ModelFiles::default(), Some(cache.path())),
                None,
                "{json}"
            );
        }
    }

    #[test]
    fn siglip_labels_come_from_the_taxonomy_in_the_model_files_not_its_path() {
        let taxonomy = "[p]\nid = 1\n[p.c]\nid = 10\nprompts = [\"x\"]\n";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tax.toml");
        std::fs::write(&path, taxonomy).unwrap();
        let cfg = model(&format!(
            "architecture = \"siglip\"\nrepo = \"{REPO}\"\ntaxonomy_file = {:?}\n",
            path.display().to_string()
        ));
        let files = ModelFiles::read(&cfg);
        std::fs::remove_file(&path).unwrap();
        let expected: Vec<(u32, String)> = Taxonomy::parse(taxonomy)
            .unwrap()
            .children
            .into_iter()
            .map(|c| (c.id, c.name))
            .collect();
        assert_eq!(expected.len(), 1);
        assert_eq!(names(cfg.labels(&files, None)), Some(expected));
        // Files that hold no taxonomy give none, though the path is set.
        assert_eq!(cfg.labels(&ModelFiles::default(), None), None);
    }

    #[test]
    fn a_hub_model_hashes_the_same_with_revision_unset_and_set_to_main() {
        let files = ModelFiles::default();
        for arch in TEXT_ARCHITECTURES {
            let unset = classifier(arch, "");
            let main = classifier(arch, "revision = \"main\"\n");
            let pinned = classifier(arch, "revision = \"0123abc\"\n");
            assert_eq!(unset.revision(), "main");
            assert_eq!(
                output_settings(&unset, &files, None),
                output_settings(&main, &files, None)
            );
            assert_eq!(
                output_settings(&unset, &files, None).unwrap()["revision"],
                "main"
            );
            for device in [DeviceKind::Cpu, DeviceKind::Metal] {
                assert_eq!(
                    unset.output_fingerprint(&files, None, device),
                    main.output_fingerprint(&files, None, device),
                    "{arch}"
                );
            }
            assert_eq!(
                unset.config_revision(&files, None),
                main.config_revision(&files, None),
                "{arch}"
            );
            assert_ne!(
                unset.config_revision(&files, None),
                pinned.config_revision(&files, None),
                "{arch}"
            );
        }
    }

    #[test]
    fn a_path_model_hashes_no_revision() {
        let dir = tempfile::tempdir().unwrap();
        for arch in TEXT_ARCHITECTURES {
            let cfg = model(&format!(
                "architecture = \"{arch}\"\npath = {:?}\n",
                dir.path().display().to_string()
            ));
            let settings = output_settings(&cfg, &ModelFiles::default(), None).unwrap();
            assert!(!settings.contains_key("revision"), "{arch}: {settings:?}");
        }
    }

    const SAMPLING: &str = "[[strategies.s.sampling]]\nstep = 1\nmethod = \"fps\"\nfps = 1.0\n";
    const PDQ: &str =
        "architecture = \"pdq\"\nhash_list = \"/a/list.txt\"\ncategories = { 1 = \"known\" }\n";
    const PDQ_DATABASE: &str = "architecture = \"pdq\"\nhash_source = \"database\"\n\
                                categories = { 1 = \"known\" }\n";
    const SIGLIP: &str = "labels = [\"a\", \"b\"]\n";

    fn strategy(toml: &str) -> StrategyConfig {
        format!(
            "[models.m]\narchitecture = \"vit\"\nrepo = \"r\"\n[strategies.s]\n{toml}{SAMPLING}"
        )
        .parse::<apollo_config::Config>()
        .unwrap()
        .strategies
        .remove("s")
        .unwrap()
    }

    fn cpu() -> DeviceNumerics {
        DeviceNumerics::from(&candle_core::Device::Cpu)
    }

    fn list(text: &str) -> ModelFiles {
        let mut files = ModelFiles::default();
        files.hash_list = Some(Arc::from(text));
        files
    }

    /// `sr1` and `mr1` of `cfg` without files, on the CPU.
    fn keys(
        cfg: &ModelConfig, strategy: Option<&StrategyConfig>,
    ) -> (Option<String>, Option<String>) {
        let files = ModelFiles::default();
        (cfg.sr1(&files, strategy, &cpu()), cfg.mr1(&files, strategy))
    }

    /// Asserts that `a` and `b` differ in both `sr1` and `mr1`.
    fn assert_both_differ(
        a: &(Option<String>, Option<String>), b: &(Option<String>, Option<String>), case: &str,
    ) {
        assert!(a.0.is_some() && a.1.is_some(), "{case}: {a:?}");
        assert_ne!(a.0, b.0, "{case}: sr1");
        assert_ne!(a.1, b.1, "{case}: mr1");
    }

    #[test]
    fn sr1_and_mr1_are_stable_and_carry_their_prefixes() {
        // pdq has no numerics, so these hold in every build. A change here
        // drops every cached result or discards every checkpoint: bump an
        // output version only when outputs change.
        let pdq = model(PDQ);
        let files = list("ab 1\n");
        assert_eq!(
            pdq.sr1(&files, None, &cpu()).as_deref(),
            Some("sr1:c5e14a1e960bcb03ab5d24a18e540542789cfcf01ca6187a9271ffd54a45b66e")
        );
        assert_eq!(
            pdq.mr1(&files, None).as_deref(),
            Some("mr1:dce3de2ec92df3876867a4a27fa977167a94cd1e1ba88e61b7b0429c50fcf2ec")
        );
        // A model computed on the device, whatever this build's CPU features.
        assert_eq!(
            classifier("vit", "")
                .mr1(&ModelFiles::default(), None)
                .as_deref(),
            Some("mr1:72318633e7da1dcfa544d33ab449636109f9e704439c962ff7c2faf40cdaab3a")
        );
        let (sr1, mr1) = keys(&classifier("vit", ""), None);
        let (sr1, mr1) = (sr1.unwrap(), mr1.unwrap());
        assert!(sr1.starts_with("sr1:") && sr1.len() == 4 + 64, "{sr1}");
        assert!(mr1.starts_with("mr1:") && mr1.len() == 4 + 64, "{mr1}");
    }

    #[test]
    fn sr1_names_the_numerics_and_mr1_does_not() {
        let files = ModelFiles::default();
        for arch in TEXT_ARCHITECTURES {
            let cfg = classifier(arch, "");
            let numerics = cpu();
            assert_eq!(
                cfg.sr1(&files, None, &numerics),
                cfg.sr1_with(&files, None, numerics.as_str()),
                "{arch}"
            );
            assert_ne!(
                cfg.sr1_with(&files, None, "cpu-a"),
                cfg.sr1_with(&files, None, "cpu-b"),
                "{arch}"
            );
            let settings = cfg.scan_settings(&files, None).unwrap();
            assert!(!settings.contains_key("numerics"), "{arch}: {settings:?}");
            assert_eq!(
                cfg.mr1(&files, None),
                Some(format!("mr1:{}", digest(settings))),
                "{arch}"
            );
        }
        // pdq computes the same on any device.
        let pdq = model(PDQ);
        let files = list("ab 1\n");
        assert_eq!(
            pdq.sr1_with(&files, None, "cpu-a"),
            pdq.sr1_with(&files, None, "metal-b")
        );
    }

    #[test]
    fn sr1_and_mr1_follow_their_own_output_versions() {
        let files = list("ab 1\n");
        let pdq = model(PDQ);
        let mut settings = pdq.scan_settings(&files, None).unwrap();
        assert_eq!(settings["output"], OUTPUT_VERSION);
        let mut for_mr1 = settings.clone();
        for_mr1.insert("pdq_output".into(), PDQ_RESULT_VERSION.into());
        assert_eq!(
            pdq.mr1(&files, None),
            Some(format!("mr1:{}", digest(for_mr1)))
        );
        settings.insert("pdq_output".into(), PDQ_OUTPUT_VERSION.into());
        assert_eq!(
            pdq.sr1(&files, None, &cpu()),
            Some(format!("sr1:{}", digest(settings)))
        );
    }

    #[test]
    fn a_device_setting_changes_neither_sr1_nor_mr1() {
        for arch in TEXT_ARCHITECTURES {
            let plain = keys(&classifier(arch, ""), None);
            assert!(plain.1.is_some(), "{arch}");
            for device in ["auto", "cpu", "metal:1", "cuda"] {
                let placed = classifier(arch, &format!("device = \"{device}\"\n"));
                assert_eq!(keys(&placed, None), plain, "{arch} {device}");
            }
        }
    }

    #[test]
    fn without_an_explicit_scan_a_trigger_edit_changes_sr1_and_mr1_of_a_scan_model() {
        let s = strategy("early_exit = true\n");
        for arch in TEXT_ARCHITECTURES {
            let base = keys(&classifier(arch, "trigger = { labels = [1] }\n"), Some(&s));
            for (case, edit) in [
                ("no trigger", ""),
                ("labels", "trigger = { labels = [0] }\n"),
                ("threshold", "trigger = { labels = [1], threshold = 0.5 }\n"),
                // A scan that sets one key takes the other from the trigger.
                (
                    "threshold under scan labels",
                    "trigger = { labels = [1], threshold = 0.5 }\nscan = { labels = [1] }\n",
                ),
                (
                    "labels under a scan threshold",
                    "trigger = { labels = [0] }\nscan = { threshold = 0.85 }\n",
                ),
            ] {
                assert_both_differ(&base, &keys(&classifier(arch, edit), Some(&s)), case);
            }
            // The same labels and threshold, from the trigger or the scan.
            assert_eq!(
                keys(
                    &classifier(
                        arch,
                        "trigger = { labels = [1] }\nscan = { labels = [1] }\n"
                    ),
                    Some(&s)
                ),
                base,
                "{arch}"
            );
        }
    }

    #[test]
    fn with_an_explicit_scan_a_trigger_edit_leaves_sr1_and_mr1() {
        let s = strategy("early_exit = true\n");
        let scan = "scan = { labels = [0, 1], threshold = 0.4 }\n";
        for arch in TEXT_ARCHITECTURES {
            for strategy in [None, Some(&s)] {
                let base = keys(
                    &classifier(arch, &format!("trigger = {{ labels = [1] }}\n{scan}")),
                    strategy,
                );
                assert!(base.1.is_some(), "{arch}");
                for trigger in [
                    "",
                    "trigger = { labels = [0] }\n",
                    "trigger = { labels = [0, 1], threshold = 0.5 }\n",
                ] {
                    assert_eq!(
                        keys(&classifier(arch, &format!("{trigger}{scan}")), strategy),
                        base,
                        "{arch} {trigger:?} {:?}",
                        strategy.is_some()
                    );
                }
            }
        }
    }

    #[test]
    fn without_a_strategy_neither_the_trigger_nor_the_scan_changes_sr1_or_mr1() {
        for arch in TEXT_ARCHITECTURES {
            let base = keys(&classifier(arch, ""), None);
            for edit in [
                "trigger = { labels = [1] }\n",
                "trigger = { labels = [0], threshold = 0.5 }\n",
                "trigger = { labels = [1] }\nscan = { labels = [0, 1], threshold = 0.4 }\n",
            ] {
                assert_eq!(keys(&classifier(arch, edit), None), base, "{arch} {edit:?}");
            }
        }
    }

    #[test]
    fn a_changed_scan_or_score_threshold_changes_sr1_and_mr1() {
        let s = strategy("early_exit = true\n");
        for arch in TEXT_ARCHITECTURES {
            let scanned = |scan: &str| {
                keys(
                    &classifier(
                        arch,
                        &format!("trigger = {{ labels = [1] }}\nscan = {scan}\n"),
                    ),
                    Some(&s),
                )
            };
            let base = scanned("{ labels = [0, 1], threshold = 0.4 }");
            for scan in [
                "{ labels = [1], threshold = 0.4 }",
                "{ labels = [0, 1], threshold = 0.5 }",
                "{ labels = [0, 1] }",
            ] {
                assert_both_differ(&base, &scanned(scan), scan);
            }
        }
        let siglip = |extra: &str| keys(&classifier("siglip", &format!("{SIGLIP}{extra}")), None);
        let base = siglip("");
        let low = siglip("score_threshold = 0.1\n");
        assert_both_differ(&low, &base, "score_threshold set");
        assert_both_differ(
            &low,
            &siglip("score_threshold = 0.2\n"),
            "score_threshold edited",
        );
    }

    #[test]
    fn the_batch_size_changes_sr1_and_mr1_only_for_a_scan_that_confirms() {
        let confirming = strategy("confirm = 2\n");
        let plain = strategy("");
        let sized = |n: u32, s: &StrategyConfig| {
            keys(
                &classifier("vit", &format!("max_concurrent = {n}\n")),
                Some(s),
            )
        };
        assert_both_differ(&sized(1, &confirming), &sized(8, &confirming), "confirming");
        assert_eq!(sized(1, &plain), sized(8, &plain));
        assert_eq!(
            keys(&classifier("vit", "max_concurrent = 1\n"), None),
            keys(&classifier("vit", "max_concurrent = 8\n"), None)
        );
    }

    #[test]
    fn scheduling_settings_keep_sr1_and_mr1() {
        let base = keys(&classifier("vit", ""), None);
        for change in [
            "enabled = true\n",
            "keep_in_memory = true\n",
            "timeout = 5\n",
            "max_pending = 3\n",
            "priority = 9\n",
            "video_strategy = \"s\"\n",
        ] {
            assert_eq!(keys(&classifier("vit", change), None), base, "{change}");
        }
        // A file at another path, with the same contents.
        let files = list("ab 1\n");
        let moved = model(&PDQ.replace("/a/list.txt", "/b/other.txt"));
        assert_eq!(
            moved.sr1(&files, None, &cpu()),
            model(PDQ).sr1(&files, None, &cpu())
        );
        assert_eq!(moved.mr1(&files, None), model(PDQ).mr1(&files, None));
    }

    #[test]
    fn a_pdq_model_with_its_list_in_the_database_has_no_sr1_but_an_mr1_naming_the_list() {
        let files = ModelFiles::default();
        let known = model(&format!("{PDQ_DATABASE}list = \"known\"\n"));
        let other = model(&format!("{PDQ_DATABASE}list = \"other\"\n"));
        assert_eq!(known.sr1(&files, None, &cpu()), None);
        assert!(known.mr1(&files, None).is_some());
        assert_ne!(known.mr1(&files, None), other.mr1(&files, None));
    }

    #[test]
    fn an_unread_file_gives_neither_sr1_nor_mr1() {
        assert_eq!(keys(&model(PDQ), None), (None, None));
    }

    #[test]
    fn a_hub_model_hashes_sr1_and_mr1_the_same_with_revision_unset_and_set_to_main() {
        let files = ModelFiles::default();
        for arch in TEXT_ARCHITECTURES {
            let unset = classifier(arch, "");
            let main = classifier(arch, "revision = \"main\"\n");
            let pinned = classifier(arch, "revision = \"0123abc\"\n");
            assert_eq!(keys(&unset, None), keys(&main, None), "{arch}");
            assert_eq!(
                unset.scan_settings(&files, None).unwrap()["revision"],
                "main"
            );
            assert_both_differ(&keys(&unset, None), &keys(&pinned, None), arch);
        }
    }

    #[test]
    fn a_path_model_hashes_no_revision_in_sr1_or_mr1() {
        let dir = folder(&[("config.json", FOLDER_CONFIG)]);
        for arch in TEXT_ARCHITECTURES {
            let cfg = path_model(arch, dir.path(), "");
            let files = hashed(&cfg);
            let settings = cfg.scan_settings(&files, None).unwrap();
            assert!(!settings.contains_key("revision"), "{arch}: {settings:?}");
            assert!(cfg.mr1(&files, None).is_some(), "{arch}");
        }
    }

    const FOLDER_CONFIG: &str = r#"{"id2label": {"0": "safe", "1": "nsfw"}}"#;

    fn folder(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        dir
    }

    fn path_model(arch: &str, dir: &Path, extra: &str) -> ModelConfig {
        model(&format!(
            "architecture = \"{arch}\"\npath = {:?}\n{extra}",
            dir.display().to_string()
        ))
    }

    /// `cfg`'s files, its folder hashed through a cache of its own.
    fn hashed(cfg: &ModelConfig) -> ModelFiles {
        let base = tempfile::tempdir().unwrap();
        ModelFiles::read_hashed("m", cfg, &mut FileHashCache::open(base.path())).unwrap()
    }

    fn path_keys(cfg: &ModelConfig) -> (Option<String>, Option<String>) {
        let files = hashed(cfg);
        (cfg.sr1(&files, None, &cpu()), cfg.mr1(&files, None))
    }

    #[test]
    fn a_path_model_hashes_each_file_by_name_and_blake3_and_the_folder_labels_never_the_path() {
        let dir = folder(&[("config.json", FOLDER_CONFIG), ("weights.bin", "w")]);
        let cfg = path_model("vit", dir.path(), "");
        let settings = cfg.scan_settings(&hashed(&cfg), None).unwrap();
        let blake3 = |text: &str| blake3::hash(text.as_bytes()).to_hex().to_string();
        assert_eq!(
            settings["files"],
            serde_json::json!({
                "config.json": blake3(FOLDER_CONFIG),
                "weights.bin": blake3("w"),
            })
        );
        assert_eq!(settings["id2label"], serde_json::json!(["safe", "nsfw"]));
        let text = serde_json::Value::Object(settings).to_string();
        let folder_name = dir
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(!text.contains(&folder_name), "{text}");
    }

    #[test]
    fn folder_labels_hash_as_the_same_labels_in_a_labels_file_do() {
        let dir = folder(&[("config.json", FOLDER_CONFIG)]);
        let labels = folder(&[("labels.json", r#"{"0": "safe", "1": "nsfw"}"#)]);
        let from_folder = path_model("vit", dir.path(), "");
        let from_file = path_model(
            "vit",
            dir.path(),
            &with_file("", &labels.path().join("labels.json")),
        );
        let folder_settings = from_folder
            .scan_settings(&hashed(&from_folder), None)
            .unwrap();
        let file_settings = from_file.scan_settings(&hashed(&from_file), None).unwrap();
        assert_eq!(folder_settings["id2label"], file_settings["id2label"]);
        assert_eq!(path_keys(&from_folder), path_keys(&from_file));
    }

    #[test]
    fn a_path_model_whose_folder_is_not_hashed_has_neither_sr1_nor_mr1() {
        let dir = folder(&[("config.json", FOLDER_CONFIG)]);
        let cfg = path_model("vit", dir.path(), "");
        let files = ModelFiles::read(&cfg);
        assert_eq!(cfg.sr1(&files, None, &cpu()), None);
        assert_eq!(cfg.mr1(&files, None), None);
    }

    #[test]
    fn broken_folder_labels_give_neither_sr1_nor_mr1() {
        let dir = folder(&[("config.json", "{}")]);
        assert_eq!(path_keys(&path_model("vit", dir.path(), "")), (None, None));
    }

    #[test]
    fn a_changed_or_added_file_changes_sr1_and_mr1() {
        let dir = folder(&[("config.json", FOLDER_CONFIG), ("weights.bin", "w")]);
        let cfg = path_model("vit", dir.path(), "");
        let before = path_keys(&cfg);
        std::fs::write(dir.path().join("weights.bin"), "v").unwrap();
        let edited = path_keys(&cfg);
        assert_both_differ(&before, &edited, "edited");
        std::fs::write(dir.path().join("extra.json"), "{}").unwrap();
        assert_both_differ(&edited, &path_keys(&cfg), "added");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_hashed_by_its_target_and_a_changed_target_changes_sr1_and_mr1() {
        let targets = folder(&[("a.bin", "a"), ("b.bin", "b")]);
        let dir = folder(&[("config.json", FOLDER_CONFIG)]);
        let link = dir.path().join("weights.bin");
        std::os::unix::fs::symlink(targets.path().join("a.bin"), &link).unwrap();
        let cfg = path_model("vit", dir.path(), "");
        let copy = folder(&[("config.json", FOLDER_CONFIG), ("weights.bin", "a")]);
        let first = path_keys(&cfg);
        assert_eq!(first, path_keys(&path_model("vit", copy.path(), "")));
        std::fs::write(targets.path().join("a.bin"), "edited").unwrap();
        let edited = path_keys(&cfg);
        assert_both_differ(&first, &edited, "target edited");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(targets.path().join("b.bin"), &link).unwrap();
        assert_both_differ(&edited, &path_keys(&cfg), "retargeted");
    }

    #[test]
    fn the_same_files_in_two_folders_at_different_times_give_the_same_sr1_and_mr1() {
        let files = [("config.json", FOLDER_CONFIG), ("weights.bin", "w")];
        let one = folder(&files);
        let two = folder(&files);
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(two.path().join("weights.bin"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let (a, b) = (
            path_model("vit", one.path(), ""),
            path_model("vit", two.path(), ""),
        );
        assert_ne!(a.path, b.path);
        let keys = path_keys(&a);
        assert!(keys.0.is_some() && keys.1.is_some(), "{keys:?}");
        assert_eq!(keys, path_keys(&b));
    }

    #[test]
    fn a_hub_model_hashes_no_files_and_no_folder_labels() {
        for arch in TEXT_ARCHITECTURES {
            let cfg = classifier(arch, "");
            let settings = cfg.scan_settings(&ModelFiles::read(&cfg), None).unwrap();
            assert!(!settings.contains_key("files"), "{arch}: {settings:?}");
            assert!(!settings.contains_key("id2label"), "{arch}: {settings:?}");
        }
    }
}
