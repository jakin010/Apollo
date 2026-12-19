//! What a model's results depend on, hashed two ways.
//!
//! - The output fingerprint ([`ModelConfigExt::output_fingerprint`]), the key
//!   its results are cached under. Two models with the same fingerprint give the same output
//!   for the same bytes, so they may share cached results (across restarts,
//!   and across instances sharing a database). It names what computes the
//!   numbers, so it differs between devices and CPUs.
//! - The config revision ([`ModelConfigExt::config_revision`]), reported with
//!   each result, so a client can find the results given under an older config. The same
//!   settings, without what computes the numbers.
//!
//! And a pipeline's definition, hashed ([`PipelineConfigExt::revision`]).
//!
//! [`ModelConfigExt::output_fingerprint`]: crate::ModelConfigExt::output_fingerprint
//! [`ModelConfigExt::config_revision`]: crate::ModelConfigExt::config_revision
//! [`PipelineConfigExt::revision`]: crate::PipelineConfigExt::revision

use sha2::{Digest, Sha256};

use apollo_domain::Architecture;

use crate::{DeviceKind, DeviceNumerics};

/// The version of Apollo's own output, part of every fingerprint. Bump it when
/// a code change alters what a successful run outputs for the same bytes and
/// config (preprocessing, scan planning or aggregation, result shapes), so
/// results cached before it are no longer served.
pub const OUTPUT_VERSION: u32 = 1;

/// The version of a `pdq` model's own output, on top of [`OUTPUT_VERSION`]
/// (part of its fingerprints only, so a change to it leaves the cached
/// results of the other models, costly to compute again, in place). 1: a
/// classification says when the image had no usable hash (`low_quality`);
/// results cached before it can't tell that from a clean image. 2: it says
/// which list entry each match came from (`matches`); results cached
/// before it have none.
pub(crate) const PDQ_OUTPUT_VERSION: u32 = 2;

/// The version of what a `pdq` model's results say, part of its config
/// revisions in place of [`PDQ_OUTPUT_VERSION`]: that version when it last
/// changed what results say (1: `low_quality`), not when it only added to
/// them (2: `matches`), so a client isn't sent to check again results whose
/// predictions would come out the same.
pub(crate) const PDQ_RESULT_VERSION: u32 = 1;

/// The version of the config and pipeline revision formats,
/// in their prefixes: bump it only when the same config would hash
/// differently (a key renamed, a value written another way).
pub(crate) const REVISION_VERSION: u32 = 1;

/// The sha-256 hex of `v` serialized: serde_json's map is ordered by key, so
/// this is canonical.
pub(crate) fn digest(v: serde_json::Map<String, serde_json::Value>) -> String {
    let bytes = serde_json::to_vec(&serde_json::Value::Object(v)).expect("a JSON value serializes");
    sha256_hex(&bytes)
}

/// What computes the numbers: the device, and on the CPU its architecture
/// and the speed features in use (they move scores in the last digits), as
/// [`DeviceNumerics::cpu_flags`] gives them. `None` for `pdq`, plain integer
/// code whatever it runs on.
pub(crate) fn numerics(architecture: Architecture, device: DeviceKind) -> Option<String> {
    if architecture == Architecture::Pdq {
        return None;
    }
    let DeviceKind::Cpu = device else {
        return Some(device.to_string());
    };
    Some(DeviceNumerics::cpu_flags())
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
