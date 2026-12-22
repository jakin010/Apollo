//! A model's own checks. Those that need other sections are [`crate::Config::validate`]'s.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{HashSource, LabelMap, ModelConfig, Taxonomy};
use crate::error::ConfigError;
use apollo_domain::{Architecture, HashList, ListName, ModelInput, OutputKind, ParseHashListError};

/// The fewest pixels PaddleOCR-VL reads an image at (its
/// `preprocessor_config.json` `min_pixels`); a smaller `max_pixels` could not
/// be met.
const MIN_READ_PIXELS: u64 = 147_384;

/// A SigLIP score threshold: from 0 to 1, with at most two decimals (scores
/// are calibrated so that hundredths are fine enough). Tolerates f32 rounding.
pub(crate) fn is_score_threshold(t: f64) -> bool {
    (0.0..=1.0).contains(&t) && (t * 100.0 - (t * 100.0).round()).abs() < 1e-4
}

impl ModelConfig {
    /// Collect the model's own problems. Gives the labels `id2label`,
    /// `labels_file` or a `path` folder's `config.json` names, when they are
    /// valid.
    pub(crate) fn validate(&self, label: &str, errs: &mut Vec<String>) -> Option<LabelMap> {
        // Any model that gives scores may have a trigger: its results say
        // whether it fired. (A model that reads text has none: refused in
        // `check_architecture`.)
        if self.trigger.as_ref().is_some_and(|t| t.labels.is_empty()) {
            errs.push(format!(
                "model '{label}': trigger must list at least one label"
            ));
        }
        if !self.labels.is_empty() && self.taxonomy_file.is_some() {
            errs.push(format!(
                "model '{label}': set either `labels` or `taxonomy_file`, not both"
            ));
        }
        if let Some(tf) = &self.taxonomy_file
            && !Path::new(tf).exists()
        {
            errs.push(format!(
                "model '{label}': taxonomy file `{}` does not exist",
                tf
            ));
        }
        if self.max_concurrent == 0 {
            errs.push(format!(
                "model '{label}': max_concurrent must be at least 1"
            ));
        }
        self.check_source(label, errs);
        self.check_device(label, errs);
        self.check_architecture(label, errs);
        self.check_scan(label, errs);
        let labels = self.configured_labels(label, errs);
        if let Some(labels) = &labels {
            let source = match (&self.id2label, &self.labels_file) {
                (Some(_), _) => "`id2label`",
                (None, Some(_)) => "`labels_file`",
                (None, None) => "the folder's `config.json`",
            };
            let ids = [
                (
                    "trigger",
                    self.trigger.as_ref().map(|t| t.labels.as_slice()),
                ),
                ("scan", self.scan.as_ref().and_then(|s| s.labels.as_deref())),
            ];
            for (key, ids) in ids {
                for &id in ids
                    .unwrap_or_default()
                    .iter()
                    .filter(|&&id| !labels.contains(id))
                {
                    errs.push(format!(
                        "model '{label}': {key} label id {id} is not one of its labels (ids 0 to {} in {source})",
                        labels.len() - 1
                    ));
                }
            }
        }
        labels
    }

    /// A `scan` names at least one label, its own or the trigger's, and a
    /// threshold from 0 to 1. (Its ids are checked with the trigger's.)
    fn check_scan(&self, label: &str, errs: &mut Vec<String>) {
        let Some(scan) = &self.scan else {
            return;
        };
        match (&scan.labels, &self.trigger) {
            (Some(ids), _) if ids.is_empty() => {
                errs.push(format!(
                    "model '{label}': scan must list at least one label"
                ));
            }
            (None, None) => errs.push(format!(
                "model '{label}': scan needs `labels`, or a `trigger` to take them from"
            )),
            _ => {}
        }
        if let Some(t) = scan.threshold
            && !(0.0..=1.0).contains(&t)
        {
            errs.push(format!(
                "model '{label}': scan threshold must be from 0 to 1 (got {t})"
            ));
        }
    }

    /// Where the model's files come from: a Hub `repo` (at an optional
    /// `revision`) or a local `path` folder, one of them for every
    /// architecture but `pdq`, which has no files.
    fn check_source(&self, label: &str, errs: &mut Vec<String>) {
        let has_repo = !self.repo.is_empty();
        if self.architecture == Architecture::Pdq {
            if self.path.is_some() {
                errs.push(format!(
                    "model '{label}': `path` does not apply (architecture \"pdq\")"
                ));
            }
            return;
        }
        match &self.path {
            None if !has_repo => {
                errs.push(format!("model '{label}': `repo` or `path` is required"));
            }
            None => {}
            Some(folder) => {
                if has_repo {
                    errs.push(format!(
                        "model '{label}': set either `repo` or `path`, not both"
                    ));
                }
                if self.revision.is_some() {
                    errs.push(format!(
                        "model '{label}': `revision` only applies with `repo`, not with `path`"
                    ));
                }
                if let Err(problem) = Self::check_folder(Path::new(folder)) {
                    errs.push(format!("model '{label}': `path` '{folder}' {problem}"));
                }
            }
        }
    }

    /// Check that `folder` is a folder that can be listed (symlinks followed).
    fn check_folder(folder: &Path) -> Result<(), String> {
        match std::fs::metadata(folder) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err("does not exist".into()),
            Err(e) => Err(format!("cannot be read: {e}")),
            Ok(meta) if !meta.is_dir() => Err("is a file, not a folder".into()),
            Ok(_) => std::fs::read_dir(folder)
                .map(drop)
                .map_err(|e| format!("cannot be read: {e}")),
        }
    }

    /// A `device` parses, and is not set on `pdq`, which hashes on the CPU
    /// whatever it says.
    fn check_device(&self, label: &str, errs: &mut Vec<String>) {
        let Some(device) = self.device() else {
            return;
        };
        if self.architecture == Architecture::Pdq {
            errs.push(format!(
                "model '{label}': `device` does not apply (architecture \"pdq\" runs on the CPU)"
            ));
        } else if let Err(e) = device {
            errs.push(format!("model '{label}': {e}"));
        }
    }

    /// A `siglip` model scores its `labels` or its taxonomy's prompts, so it
    /// needs one of them, and a taxonomy that parses. (Both set, or a missing
    /// file, is `validate`'s.)
    fn check_siglip_labels(&self, label: &str, errs: &mut Vec<String>) {
        match &self.taxonomy_file {
            None if self.labels.is_empty() => errs.push(format!(
                "model '{label}': siglip models need `labels` or a `taxonomy_file`"
            )),
            Some(file) if Path::new(file).exists() => {
                let problem = match std::fs::read_to_string(file) {
                    Err(e) => Some(format!("cannot be read: {e}")),
                    Ok(text) => Taxonomy::parse(&text).err().map(|e| match e {
                        ConfigError::Parse(message) => format!(
                            "does not parse: {}",
                            message.strip_prefix("taxonomy: ").unwrap_or(&message)
                        ),
                        other => other.to_string(),
                    }),
                };
                if let Some(problem) = problem {
                    errs.push(format!(
                        "model '{label}': `taxonomy_file` '{file}' {problem}"
                    ));
                }
            }
            _ => {}
        }
    }

    /// `vit` and the text models name their labels by id; the others have
    /// labels of their own (`siglip`, `pdq`) or none (`paddleocr_vl`).
    pub(super) fn takes_label_map(&self) -> bool {
        self.architecture == Architecture::Vit || self.architecture.input() == ModelInput::Text
    }

    /// The labels of inline `id2label`, else of `labels_file`, else of the
    /// `path` folder's `config.json`; the later ones are then not read. `None`
    /// when none is set, the architecture takes none, the folder is missing
    /// (`check_source` says so), or they are invalid (the error is in `errs`).
    fn configured_labels(&self, label: &str, errs: &mut Vec<String>) -> Option<LabelMap> {
        if !self.takes_label_map() {
            return None;
        }
        let parsed = match (self.inline_labels(), &self.labels_file) {
            (Some(inline), _) => inline.map_err(|e| format!("`id2label` {e}")),
            (None, Some(path)) => match std::fs::read(path) {
                Ok(bytes) => {
                    LabelMap::from_json(&bytes).map_err(|e| format!("`labels_file` '{path}' {e}"))
                }
                Err(e) => Err(format!("`labels_file` '{path}' cannot be read: {e}")),
            },
            (None, None) => {
                let file = self
                    .folder_labels_file()
                    .filter(|file| file.parent().is_some_and(Path::is_dir))?;
                let shown = file.display();
                match std::fs::read(&file) {
                    Ok(bytes) => LabelMap::from_model_config(&bytes)
                        .map_err(|e| format!("the folder's `config.json` '{shown}' {e}")),
                    Err(e) => Err(format!(
                        "the folder's `config.json` '{shown}' cannot be read: {e}"
                    )),
                }
            }
        };
        match parsed {
            Ok(labels) => Some(labels),
            Err(e) => {
                errs.push(format!("model '{label}': {e}"));
                None
            }
        }
    }

    /// The fields each architecture needs, and those it cannot use.
    fn check_architecture(&self, label: &str, errs: &mut Vec<String>) {
        let arch = self.architecture.as_str();
        // Fields set where they have no meaning, collected apart from `errs` so
        // the arms below can add to it too.
        let mut misplaced = Vec::new();
        let mut not_for = |field: &str, set: bool, why: &str| {
            if set {
                misplaced.push(format!(
                    "model '{label}': `{field}` {why} (architecture \"{arch}\")"
                ));
            }
        };
        let pdq_fields = [
            ("hash_list", self.hash_list.is_some()),
            ("categories", !self.categories.is_empty()),
            ("max_distance", self.max_distance.is_some()),
            ("min_quality", self.min_quality.is_some()),
            ("match_rotations", self.match_rotations.is_some()),
            ("hash_source", self.hash_source.is_some()),
            ("list", self.list.is_some()),
            ("emit_hashes", self.emit_hashes.is_some()),
        ];
        let siglip_fields = [
            ("labels", !self.labels.is_empty()),
            ("taxonomy_file", self.taxonomy_file.is_some()),
            ("prompt_template", self.prompt_template.is_some()),
            ("score_threshold", self.score_threshold.is_some()),
            ("max_results", self.max_results.is_some()),
        ];
        let is_text = self.architecture.input() == ModelInput::Text;
        let reads_text = self.architecture.output() == OutputKind::Text;
        if !self.takes_label_map() {
            for (field, set) in [
                ("id2label", self.id2label.is_some()),
                ("labels_file", self.labels_file.is_some()),
            ] {
                not_for(field, set, "only applies to vit and text models");
            }
        }
        if self.architecture != Architecture::Pdq {
            for (field, set) in pdq_fields {
                not_for(field, set, "only applies to architecture \"pdq\"");
            }
        }
        if !is_text {
            not_for(
                "multi_label",
                self.multi_label.is_some(),
                "only applies to text models",
            );
        }
        if !is_text && !reads_text {
            not_for(
                "max_tokens",
                self.max_tokens.is_some(),
                "only applies to text models and paddleocr_vl",
            );
        }
        if !reads_text {
            not_for(
                "max_pixels",
                self.max_pixels.is_some(),
                "only applies to paddleocr_vl (see [limits].max_pixels to refuse large images)",
            );
            not_for(
                "min_confidence",
                self.min_confidence.is_some(),
                "only applies to paddleocr_vl",
            );
        }
        match self.architecture {
            Architecture::Vit | Architecture::Siglip => {
                if let Some(t) = self.score_threshold
                    && !is_score_threshold(f64::from(t))
                {
                    errs.push(format!(
                        "model '{label}': score_threshold must be from 0 to 1 with at most 2 decimals (got {t})"
                    ));
                }
                if self.architecture == Architecture::Vit {
                    not_for(
                        "labels",
                        !self.labels.is_empty(),
                        "only applies to siglip; a vit model names its labels with `id2label` or `labels_file`",
                    );
                } else {
                    self.check_siglip_labels(label, errs);
                }
            }
            Architecture::Pdq => {
                if self.hash_source == Some(HashSource::Database) {
                    match &self.list {
                        None => errs.push(format!(
                            "model '{label}': hash_source = \"database\" needs the `list` to match against"
                        )),
                        Some(list) => {
                            if let Err(e) = list.parse::<ListName>() {
                                errs.push(format!("model '{label}': list `{list}`: {e}"));
                            }
                        }
                    }
                    not_for(
                        "hash_list",
                        self.hash_list.is_some(),
                        "does not apply with hash_source = \"database\"",
                    );
                } else {
                    if self.list.is_some() {
                        errs.push(format!(
                            "model '{label}': `list` only applies with hash_source = \"database\""
                        ));
                    }
                    match &self.hash_list {
                        None => {
                            errs.push(format!("model '{label}': pdq models need a `hash_list`"));
                        }
                        Some(list) if !Path::new(list).is_file() => errs.push(format!(
                            "model '{label}': hash list `{list}` does not exist"
                        )),
                        Some(list) => {
                            if let Err(e) = check_hash_list(Path::new(list), &self.categories) {
                                errs.push(format!("model '{label}': hash list `{list}`: {e}"));
                            }
                        }
                    }
                }
                if self.categories.is_empty() {
                    errs.push(format!(
                        "model '{label}': pdq models need `categories`, e.g. categories = {{ 1 = \"known\" }}"
                    ));
                }
                for id in self.categories.keys() {
                    if id.parse::<u32>().is_err() {
                        errs.push(format!(
                            "model '{label}': category id '{id}' is not a number"
                        ));
                    }
                }
                if self.max_distance.is_some_and(|d| d > 256) {
                    errs.push(format!(
                        "model '{label}': max_distance is at most 256 (the hash's bits)"
                    ));
                }
                if self.min_quality.is_some_and(|q| q > 100) {
                    errs.push(format!("model '{label}': min_quality is at most 100"));
                }
                for (field, set) in siglip_fields {
                    not_for(field, set, "does not apply");
                }
            }
            Architecture::Bert
            | Architecture::Distilbert
            | Architecture::XlmRoberta
            | Architecture::Modernbert
            | Architecture::DebertaV2 => {
                if self.max_tokens.is_some_and(|t| t < 16) {
                    errs.push(format!("model '{label}': max_tokens must be at least 16"));
                }
                for (field, set) in siglip_fields {
                    not_for(field, set, "does not apply");
                }
                not_for(
                    "video_strategy",
                    self.video_strategy.is_some(),
                    "does not apply to a text model",
                );
            }
            Architecture::PaddleocrVl => {
                if self.max_tokens == Some(0) {
                    errs.push(format!("model '{label}': max_tokens must be at least 1"));
                }
                if self
                    .min_confidence
                    .is_some_and(|c| !(0.0..=1.0).contains(&c))
                {
                    errs.push(format!(
                        "model '{label}': min_confidence must be from 0 to 1"
                    ));
                }
                if self.max_pixels.is_some_and(|p| p < MIN_READ_PIXELS) {
                    errs.push(format!(
                        "model '{label}': max_pixels must be at least {MIN_READ_PIXELS} (the model's smallest input)"
                    ));
                }
                for (field, set) in siglip_fields {
                    not_for(field, set, "does not apply");
                }
                for (field, set) in [
                    ("trigger", self.trigger.is_some()),
                    ("scan", self.scan.is_some()),
                ] {
                    not_for(
                        field,
                        set,
                        "needs labels; this model reads text (classify it with a plan step `from` this one)",
                    );
                }
            }
        }
        errs.extend(misplaced);
    }
}

/// Check a pdq hash list: that it parses, and that each entry's category is
/// one of `categories`, so a broken list is rejected before it is used.
fn check_hash_list(path: &Path, categories: &BTreeMap<String, String>) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let HashList(entries) = text
        .parse()
        .map_err(|e: ParseHashListError| e.to_string())?;
    let known: BTreeSet<u32> = categories.keys().filter_map(|k| k.parse().ok()).collect();
    match entries.iter().find(|e| !known.contains(&e.category)) {
        None => Ok(()),
        Some(e) => Err(format!(
            "line {}: category '{}' is not one of the model's `categories`",
            e.line, e.category
        )),
    }
}
