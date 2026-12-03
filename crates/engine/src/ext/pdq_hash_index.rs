use std::collections::BTreeMap;

use apollo_inference::{PdqHash, PdqHashIndex, PdqListEntry};

pub(crate) trait PdqHashIndexExt {
    /// `self` with `changes` (by hash: the new category, or `None` for a
    /// removal) applied, at `version`. `self`'s entries are in hash order, one
    /// per hash, as every copy's are, and so are the result's.
    fn with_changes(&self, version: u64, changes: BTreeMap<PdqHash, Option<u32>>) -> Self;
}

impl PdqHashIndexExt for PdqHashIndex {
    fn with_changes(&self, version: u64, changes: BTreeMap<PdqHash, Option<u32>>) -> Self {
        let old = self.entries();
        let mut entries = Vec::with_capacity(old.len() + changes.len());
        let mut changes = changes.into_iter().peekable();
        let mut i = 0;
        loop {
            let next_old = old.get(i);
            let take_change = match (next_old, changes.peek()) {
                (None, None) => break,
                (Some(_), None) => false,
                (None, Some(_)) => true,
                (Some(e), Some((h, _))) => *h <= e.hash,
            };
            if take_change {
                let (hash, category) = changes.next().expect("peeked");
                if next_old.is_some_and(|e| e.hash == hash) {
                    i += 1;
                }
                if let Some(category) = category {
                    entries.push(PdqListEntry { hash, category });
                }
            } else {
                entries.push(old[i]);
                i += 1;
            }
        }
        Self::new(version, self.epoch(), entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(n: u64) -> PdqHash {
        PdqHash([n, 0, 0, 0])
    }

    fn entries(index: &PdqHashIndex) -> Vec<(u64, u32)> {
        index
            .entries()
            .iter()
            .map(|e| (e.hash.0[0], e.category))
            .collect()
    }

    #[test]
    fn changes_merge_into_a_copy_in_hash_order() {
        let copy = PdqHashIndex::new(
            3,
            "e",
            [1, 3, 5]
                .map(|n| PdqListEntry {
                    hash: h(n),
                    category: 1,
                })
                .to_vec(),
        );
        let changes = BTreeMap::from([
            (h(0), Some(2)),
            (h(3), None),
            (h(4), Some(2)),
            (h(5), Some(7)),
            (h(6), None),
            (h(9), Some(2)),
        ]);
        let next = copy.with_changes(5, changes);
        assert_eq!((next.version(), next.epoch()), (5, "e"));
        assert_eq!(entries(&next), [(0, 2), (1, 1), (4, 2), (5, 7), (9, 2)]);
        // Nothing to change.
        let same = copy.with_changes(4, BTreeMap::new());
        assert_eq!(entries(&same), entries(&copy));
    }
}
