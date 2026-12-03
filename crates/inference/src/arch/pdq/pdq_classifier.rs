use apollo_config::{HashSource, ModelConfig};
use apollo_domain::{
    Classification, DecodedImage, HashList, Label, ParseHashListError, PerceptualHash,
};

use super::hash_index::EntryMatch;
use super::{HashIndex, ListEntry, PdqHash};
use crate::error::InferenceError;
use crate::{ImageClassifier, ModelFiles};

/// Default `max_distance`: Meta's suggested match threshold.
pub const DEFAULT_MAX_DISTANCE: u32 = 31;
/// Default `min_quality`: PDQ hashes below this are unreliable.
pub const DEFAULT_MIN_QUALITY: u32 = 50;
/// The side frames are extracted at for a video scan.
const INPUT_SIZE: u32 = 512;

/// A block list as a classifier: each image's hash against every entry.
pub(crate) struct PdqClassifier {
    /// Empty for a list in the database, which the engine matches against.
    pub(super) list: HashIndex,
    /// The list is in the database (`hash_source = "database"`): hash only,
    /// and leave the hashes in [`Classification::match_hashes`].
    pub(super) database: bool,
    /// The categories, by id.
    pub(super) labels: Vec<Label>,
    pub(super) max_distance: u32,
    pub(super) min_quality: u32,
    /// Compare all 8 dihedral variants of each image (rotations, mirrors).
    pub(super) rotations: bool,
    /// Return each image's hash with its predictions (`emit_hashes`).
    pub(super) emit_hashes: bool,
}

impl PdqClassifier {
    pub(crate) fn load(cfg: &ModelConfig, files: &ModelFiles) -> Result<Self, InferenceError> {
        let labels = category_labels(cfg)?;
        let classifier = |list: Vec<ListEntry>, labels: Vec<Label>, database: bool| Self {
            list: HashIndex::new(0, "", list),
            database,
            labels,
            max_distance: cfg.max_distance.unwrap_or(DEFAULT_MAX_DISTANCE),
            min_quality: cfg.min_quality.unwrap_or(DEFAULT_MIN_QUALITY),
            rotations: cfg.match_rotations.unwrap_or(true),
            emit_hashes: cfg.emit_hashes.unwrap_or(false),
        };
        if cfg.hash_source == Some(HashSource::Database) {
            return Ok(classifier(Vec::new(), labels, true));
        }
        let path = cfg
            .hash_list
            .as_deref()
            .ok_or_else(|| InferenceError::Config("pdq models need a `hash_list`".into()))?;
        let text = files
            .hash_list
            .as_deref()
            .ok_or_else(|| InferenceError::Config(format!("hash list {path} could not be read")))?;
        let HashList(entries) = text
            .parse()
            .map_err(|e: ParseHashListError| InferenceError::Config(format!("{path}: {e}")))?;
        let list: Vec<ListEntry> = entries.iter().map(ListEntry::from).collect();
        if let Some(e) = list
            .iter()
            .find(|e| !labels.iter().any(|l| l.id == e.category))
        {
            return Err(InferenceError::Config(format!(
                "{path}: category {} is not in the model's `categories`",
                e.category
            )));
        }
        tracing::info!(hashes = list.len(), list = %path, "loaded pdq hash list");
        Ok(classifier(list, labels, false))
    }
}

impl ImageClassifier for PdqClassifier {
    fn classify(&self, images: &[&DecodedImage]) -> Result<Vec<Classification>, InferenceError> {
        Ok(images
            .iter()
            .map(|img| {
                let (hashes, quality) = if self.rotations {
                    let (all, q) = PdqHash::dihedral(img);
                    (all.to_vec(), q)
                } else {
                    let (h, q) = PdqHash::from_image(img);
                    (vec![h], q)
                };
                // Variant 0 is the image as it is (`PdqHash::from_image`). A hash below
                // `min_quality` is not returned either: it matches unreliably.
                let hash = hashes[0];
                if quality < self.min_quality {
                    return Classification {
                        low_quality: true,
                        ..Classification::default()
                    };
                }
                let emitted = self
                    .emit_hashes
                    .then(|| PerceptualHash {
                        hash: hash.to_string(),
                        quality,
                        at: 0.0,
                    })
                    .into_iter()
                    .collect();
                if self.database {
                    // The engine matches them, against the list as it is
                    // for this task.
                    return Classification {
                        hashes: emitted,
                        match_hashes: hashes.iter().map(|h| h.0).collect(),
                        ..Classification::default()
                    };
                }
                let matches = self.list.matches(&hashes, self.max_distance);
                Classification {
                    predictions: EntryMatch::predictions(&matches, &self.labels),
                    matches: EntryMatch::list_matches(&matches),
                    hashes: emitted,
                    ..Classification::default()
                }
            })
            .collect())
    }

    fn labels(&self) -> &[Label] {
        &self.labels
    }

    fn input_size(&self) -> u32 {
        INPUT_SIZE
    }
}

/// The model's categories (`categories = { 1 = "csam" }`) as labels.
pub(crate) fn category_labels(cfg: &ModelConfig) -> Result<Vec<Label>, InferenceError> {
    cfg.categories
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
