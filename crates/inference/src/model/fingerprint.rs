//! What a model's results depend on, hashed: the versions of Apollo's own
//! output that go into [`ModelConfigExt::sr1`] and [`ModelConfigExt::mr1`],
//! and the helpers both hash with.
//!
//! [`ModelConfigExt::sr1`]: crate::ModelConfigExt::sr1
//! [`ModelConfigExt::mr1`]: crate::ModelConfigExt::mr1

use sha2::{Digest, Sha256};

/// The version of Apollo's own output, part of every `sr1` and `mr1`. Bump it when
/// a code change alters what a successful run outputs for the same bytes and
/// config (preprocessing, scan planning or aggregation, result shapes), so
/// results cached before it are no longer served.
pub const OUTPUT_VERSION: u32 = 1;

/// The version of a `pdq` model's own output, on top of [`OUTPUT_VERSION`]
/// (part of its `sr1` only, so a change to it leaves the cached
/// results of the other models, costly to compute again, in place). 1: a
/// classification says when the image had no usable hash (`low_quality`);
/// results cached before it can't tell that from a clean image. 2: it says
/// which list entry each match came from (`matches`); results cached
/// before it have none.
pub(crate) const PDQ_OUTPUT_VERSION: u32 = 2;

/// The version of what a `pdq` model's results say, part of its `mr1` in
/// place of [`PDQ_OUTPUT_VERSION`]: that version when it last
/// changed what results say (1: `low_quality`), not when it only added to
/// them (2: `matches`), so a client isn't sent to check again results whose
/// predictions would come out the same.
pub(crate) const PDQ_RESULT_VERSION: u32 = 1;

/// The sha-256 hex of `v` serialized: serde_json's map is ordered by key, so
/// this is canonical.
pub(crate) fn digest(v: serde_json::Map<String, serde_json::Value>) -> String {
    let bytes = serde_json::to_vec(&serde_json::Value::Object(v)).expect("a JSON value serializes");
    sha256_hex(&bytes)
}

/// Drop object members that are null, or empty arrays or objects, at any
/// depth (`false` and `0` stay: they are settings).
pub(crate) fn prune(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(map) => {
            for value in map.values_mut() {
                prune(value);
            }
            map.retain(|_, value| !is_empty(value));
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(prune),
        _ => {}
    }
}

fn is_empty(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => true,
        serde_json::Value::Array(items) => items.is_empty(),
        serde_json::Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
