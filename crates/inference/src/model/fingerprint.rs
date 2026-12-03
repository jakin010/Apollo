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

use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use apollo_domain::Architecture;

use crate::DeviceKind;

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
/// and the speed features in use (they move scores in the last digits): those
/// compiled in, where they apply at run time. `None` for `pdq`, plain integer
/// code whatever it runs on.
pub(crate) fn numerics(architecture: Architecture, device: DeviceKind) -> Option<String> {
    if architecture == Architecture::Pdq {
        return None;
    }
    let DeviceKind::Cpu = device else {
        return Some(device.to_string());
    };
    let mut cpu = format!("cpu-{}", std::env::consts::ARCH);
    let avx512 = cfg!(feature = "avx512") && x86_has("avx512f");
    for (on, name) in [
        // The matmul kernels without FMA are other code (old x86 CPUs).
        (cfg!(target_arch = "x86_64") && !x86_has("fma"), "no-fma"),
        (cfg!(feature = "accelerate"), "accelerate"),
        // Its kernels are picked only on CPUs that have AVX-512.
        (avx512, "avx512"),
        // `CANDLE_FAST_GELU=0` (or `false`) turns it off, as candle reads it.
        (
            cfg!(feature = "fast-gelu")
                && !std::env::var("CANDLE_FAST_GELU")
                    .is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("false")),
            "fast-gelu",
        ),
    ] {
        if on {
            cpu.push('+');
            cpu.push_str(name);
        }
    }
    // Which matmuls the AVX-512 kernels take (the fork's switch).
    if avx512 && let Ok(factor) = std::env::var("GEMM_X86_V4_FACTOR") {
        // Writing to a String cannot fail.
        let _ = write!(cpu, "+v4-factor={}", factor.trim());
    }
    Some(cpu)
}

/// Whether this x86-64 CPU has `feature` (as the matmul kernels check):
/// `avx512f` or `fma`. False elsewhere.
fn x86_has(feature: &str) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        match feature {
            "avx512f" => std::arch::is_x86_feature_detected!("avx512f"),
            "fma" => std::arch::is_x86_feature_detected!("fma"),
            _ => false,
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = feature;
        false
    }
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
