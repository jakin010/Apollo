use std::path::Path;
use std::sync::Arc;

use apollo_config::{HashSource, ModelConfig, StrategyConfig, Taxonomy};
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

    /// The model's labels, read without loading or downloading anything: from the config (siglip `labels` or `taxonomy_file`) or the
    /// repo's cached `config.json` (vit). `None` when they cannot be read that way
    /// (e.g. a vit model that was never downloaded).
    fn labels(&self, cache_dir: Option<&Path>) -> Option<Vec<Label>>;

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

    fn labels(&self, cache_dir: Option<&Path>) -> Option<Vec<Label>> {
        match self.architecture {
            Architecture::Siglip => match self.taxonomy_file.as_deref() {
                Some(path) => {
                    let tax = Taxonomy::load(Path::new(path)).ok()?;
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
        revision,
        enabled: _,
        keep_in_memory: _,
        max_concurrent,
        timeout: _,
        max_pending: _,
        priority: _,
        video_strategy: _,
        trigger,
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
        "revision": revision,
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
