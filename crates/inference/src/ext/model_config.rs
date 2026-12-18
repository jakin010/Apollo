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
use crate::{DeviceKind, ModelFiles};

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
        // The folder by its contents, not its path (Step 6 adds them).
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
        // Not hashed yet: nothing reads it (Step 6 hashes it into `sr1`).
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
}
