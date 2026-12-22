use std::collections::BTreeMap;

use apollo_config::ModelConfig;
use apollo_domain::{Classification, Label, ListMatch, Prediction};

use super::pdq_classifier::DEFAULT_MAX_DISTANCE;
use super::{ListEntry, PdqHash};
use crate::ModelConfigExt;
use crate::error::InferenceError;

/// A list entry an image matched, and how many bits apart they are (the
/// closest of the image's variants): see [`HashIndex::matches`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryMatch {
    pub entry: ListEntry,
    pub distance: u32,
}

impl EntryMatch {
    /// Whether this is a better match than `other`: fewer bits apart, or as
    /// many and a lower hash as written (hex, most significant first), so
    /// the choice between entries at one distance doesn't depend on their
    /// order in the list.
    fn better_than(&self, other: &EntryMatch) -> bool {
        let key = |m: &EntryMatch| {
            let w = m.entry.hash.0;
            (m.distance, [w[3], w[2], w[1], w[0]])
        };
        key(self) < key(other)
    }

    /// Put this match in `best` under its entry's category, unless the one
    /// there is as good or better.
    fn keep_best(self, best: &mut BTreeMap<u32, Self>) {
        best.entry(self.entry.category)
            .and_modify(|m| {
                if self.better_than(m) {
                    *m = self;
                }
            })
            .or_insert(self);
    }

    /// The predictions for the categories `matches` found (by id, with their
    /// best entry), best first: each scores `1 - distance / 256`. A category not
    /// among `labels` keeps its id, with an empty name.
    pub(super) fn predictions(matches: &BTreeMap<u32, Self>, labels: &[Label]) -> Vec<Prediction> {
        let mut predictions: Vec<Prediction> = matches
            .iter()
            .map(|(&category, m)| {
                let d = m.distance;
                let name = labels
                    .iter()
                    .find(|l| l.id == category)
                    .map_or_else(String::new, |l| l.name.clone());
                Prediction::new(category, name, 1.0 - d as f32 / 256.0)
            })
            .collect();
        predictions.sort_by(|a, b| b.score.total_cmp(&a.score));
        predictions
    }

    /// The entries `matches` found, by category, as a result reports them (at
    /// 0: a scan gives each frame's its time when it rolls them up).
    pub(super) fn list_matches(matches: &BTreeMap<u32, Self>) -> Vec<ListMatch> {
        matches
            .iter()
            .map(|(&category, m)| ListMatch {
                hash: m.entry.hash.to_string(),
                category,
                distance: m.distance,
                at: 0.0,
            })
            .collect()
    }
}

/// A list of hashes to match against, at a version of a database list (0
/// and no epoch for a `hash_list` file). Matching compares every entry, so
/// its results don't depend on the entries' order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HashIndex {
    version: u64,
    epoch: String,
    entries: Vec<ListEntry>,
}

impl HashIndex {
    pub fn new(version: u64, epoch: impl Into<String>, entries: Vec<ListEntry>) -> Self {
        Self {
            version,
            epoch: epoch.into(),
            entries,
        }
    }

    /// The list version these entries are.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The database list's epoch (see `apollo_domain::ListHeader`).
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    pub fn entries(&self) -> &[ListEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entry of `hash`, by binary search. The entries must be in hash
    /// order ([`PdqHash`]'s `Ord`), one per hash: the engine's copies of
    /// database lists are, an index of a `hash_list` file need not be.
    pub fn entry(&self, hash: &PdqHash) -> Option<ListEntry> {
        self.entries
            .binary_search_by_key(hash, |e| e.hash)
            .ok()
            .map(|i| self.entries[i])
    }

    /// The categories with an entry within `max_distance` of any of
    /// `hashes` (an image's variants), each with its entry closest to them
    /// (of those as close, the lowest hash: see [`EntryMatch`]).
    pub fn matches(&self, hashes: &[PdqHash], max_distance: u32) -> BTreeMap<u32, EntryMatch> {
        let mut best: BTreeMap<u32, EntryMatch> = BTreeMap::new();
        for entry in &self.entries {
            let distance = hashes
                .iter()
                .map(|h| h.distance(&entry.hash))
                .min()
                .unwrap_or(u32::MAX);
            if distance > max_distance {
                continue;
            }
            EntryMatch {
                entry: *entry,
                distance,
            }
            .keep_best(&mut best);
        }
        best
    }

    /// Match a classification from a `pdq` model with `hash_source =
    /// "database"` (`cfg`) against this index, the engine's copy of its list: its
    /// [`Classification::match_hashes`] become its predictions and
    /// [`Classification::matches`], as a `hash_list` model's worker would give
    /// them for the same entries, and `list_version` and `list_epoch` say
    /// which list it was. One without hashes (below `min_quality`, so
    /// `low_quality`) matches nothing.
    pub fn match_hashes(
        &self, cfg: &ModelConfig, c: &mut Classification,
    ) -> Result<(), InferenceError> {
        let hashes: Vec<PdqHash> = std::mem::take(&mut c.match_hashes)
            .into_iter()
            .map(PdqHash)
            .collect();
        c.list_version = Some(self.version());
        c.list_epoch = Some(self.epoch.clone());
        if hashes.is_empty() {
            return Ok(());
        }
        let max_distance = cfg.max_distance.unwrap_or(DEFAULT_MAX_DISTANCE);
        let matches = self.matches(&hashes, max_distance);
        c.predictions = EntryMatch::predictions(&matches, &cfg.category_labels()?);
        c.matches = EntryMatch::list_matches(&matches);
        Ok(())
    }

    /// Bring a stored result of [`HashIndex::match_hashes`] up to date with
    /// this index. A stored match stays while its entry exists, under the
    /// category the entry has now and at the stored distance, which may come
    /// from a rotated variant: only the upright hash is stored. `found` is
    /// what [`HashIndex::matches`] gives for that stored hash; the better match
    /// of a category wins. The entries must be as [`HashIndex::entry`] needs
    /// them. An error leaves `c` as it was.
    pub fn rematch(
        &self, cfg: &ModelConfig, c: &mut Classification, found: &BTreeMap<u32, EntryMatch>,
    ) -> Result<(), InferenceError> {
        let labels = cfg.category_labels()?;
        let mut matches = found.clone();
        for stored in &c.matches {
            // A hash that doesn't parse can't be an entry's.
            let entry = stored.hash.parse().ok().and_then(|h| self.entry(&h));
            if let Some(entry) = entry {
                EntryMatch {
                    entry,
                    distance: stored.distance,
                }
                .keep_best(&mut matches);
            }
        }
        c.predictions = EntryMatch::predictions(&matches, &labels);
        c.matches = EntryMatch::list_matches(&matches);
        c.list_version = Some(self.version());
        c.list_epoch = Some(self.epoch.clone());
        Ok(())
    }
}
