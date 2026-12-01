//! A model's output fingerprint: what its results depend on, as the key its
//! results are cached under. Two models with the same fingerprint give the same
//! output for the same bytes, so they may share cached results (across
//! restarts, and across instances sharing a database).

use sha2::{Digest, Sha256};

use apollo_config::{ModelConfig, StrategyConfig};
use apollo_domain::Architecture;

use crate::{DeviceKind, ModelFiles};

/// The version of Apollo's own output, part of every fingerprint. Bump it when
/// a code change alters what a successful run outputs for the same bytes and
/// config (preprocessing, scan planning or aggregation, result shapes), so
/// results cached before it are no longer served.
pub const OUTPUT_VERSION: u32 = 1;

/// The version of a `pdq` model's own output, on top of [`OUTPUT_VERSION`]
/// (part of its fingerprints only, so a change to it leaves the cached
/// results of the other models, costly to compute again, in place). 1: a
/// classification says when the image had no usable hash (`low_quality`);
/// results cached before it can't tell that from a clean image.
const PDQ_OUTPUT_VERSION: u32 = 1;

/// The fingerprint of `cfg` with its `files` (as the worker loads them), its
/// video `strategy`, on `device`: `fp<OUTPUT_VERSION>:<sha-256 hex>`. Built
/// from the settings that change outputs only; scheduling settings (`timeout`,
/// `priority`, ...), file paths and the strategy's name are left out. `None`
/// when its results aren't to be cached: a file it names couldn't be read
/// (the model can't load), or it is a `pdq` model whose list is in the
/// database (`hash_source = "database"`), which changes under it.
pub fn output_fingerprint(
    cfg: &ModelConfig,
    files: &ModelFiles,
    strategy: Option<&StrategyConfig>,
    device: DeviceKind,
) -> Option<String> {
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
        prompt_template,
        score_threshold,
        max_results,
        taxonomy_file,
        hash_list,
        categories,
        max_distance,
        min_quality,
        match_rotations,
        // `file` is what `hash_list` covers; `database` isn't cached (below).
        hash_source,
        list: _,
        emit_hashes,
        max_tokens,
        multi_label,
        max_pixels,
        min_confidence,
    } = cfg;
    if *hash_source == Some(apollo_config::HashSource::Database) {
        return None;
    }
    // A file by its contents, not its path.
    let contents = |path: &Option<String>, text: &Option<std::sync::Arc<str>>| match (path, text) {
        (None, _) => Some(None),
        (Some(_), Some(text)) => Some(Some(sha256_hex(text.as_bytes()))),
        (Some(_), None) => None,
    };
    let taxonomy = contents(taxonomy_file, &files.taxonomy)?;
    let hash_list = contents(hash_list, &files.hash_list)?;
    let mut v = serde_json::json!({
        "architecture": architecture,
        "repo": repo,
        "revision": revision,
        // Still under its old name, `early_exit`: renaming the key would
        // change the fingerprint of every model with a trigger, and so drop
        // their cached results, for nothing.
        "early_exit": trigger,
        "labels": labels,
        "prompt_template": prompt_template,
        "score_threshold": score_threshold,
        "max_results": max_results,
        "taxonomy": taxonomy,
        "hash_list": hash_list,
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
        "numerics": numerics(*architecture, device),
        "pdq_output": (*architecture == Architecture::Pdq).then_some(PDQ_OUTPUT_VERSION),
    });
    // Unset settings leave no trace, so one added later keeps every
    // fingerprint while it is unset.
    prune(&mut v);
    // serde_json's map is ordered by key, so this is canonical.
    let bytes = serde_json::to_vec(&v).expect("a JSON value serializes");
    Some(format!("fp{OUTPUT_VERSION}:{}", sha256_hex(&bytes)))
}

/// What computes the numbers: the device, and on the CPU its architecture
/// and the speed features in use (they move scores in the last digits): those
/// compiled in, where they apply at run time. `None` for `pdq`, plain integer
/// code whatever it runs on.
fn numerics(architecture: Architecture, device: DeviceKind) -> Option<String> {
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
        cpu.push_str(&format!("+v4-factor={}", factor.trim()));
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
fn prune(v: &mut serde_json::Value) {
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

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn model(toml: &str) -> ModelConfig {
        apollo_config::load::from_str(&format!("[models.m]\n{toml}"))
            .unwrap()
            .models
            .remove("m")
            .unwrap()
    }

    fn strategy(toml: &str) -> StrategyConfig {
        apollo_config::load::from_str(&format!(
            "[models.m]\narchitecture = \"vit\"\nrepo = \"r\"\n[strategies.s]\n{toml}"
        ))
        .unwrap()
        .strategies
        .remove("s")
        .unwrap()
    }

    const PDQ: &str =
        "architecture = \"pdq\"\nhash_list = \"/a/list.txt\"\ncategories = { 1 = \"known\" }\n";
    const VIT: &str = "architecture = \"vit\"\nrepo = \"org/vit\"\n";
    const SAMPLING: &str = "[[strategies.s.sampling]]\nstep = 1\nmethod = \"fps\"\nfps = 1.0\n";

    fn list(text: &str) -> ModelFiles {
        ModelFiles {
            taxonomy: None,
            hash_list: Some(Arc::from(text)),
        }
    }

    fn fp(cfg: &ModelConfig, files: &ModelFiles, s: Option<&StrategyConfig>) -> String {
        output_fingerprint(cfg, files, s, DeviceKind::Cpu).unwrap()
    }

    #[test]
    fn a_fingerprint_is_stable() {
        // pdq has no numerics, so this holds in every build. A change here
        // changes every model's cache key: bump OUTPUT_VERSION (or, for pdq
        // alone, PDQ_OUTPUT_VERSION) only when outputs change, and expect
        // this value to move with it.
        assert_eq!(
            fp(&model(PDQ), &list("ab 1\n"), None),
            "fp1:edc086daeeac588eb2b759d3f2425163cda3266f9fc1d785f9b62257bd149c60"
        );
        // A trigger, with the key it has always had.
        assert_eq!(
            fp(
                &model(&format!("{PDQ}trigger = {{ labels = [1] }}\n")),
                &list("ab 1\n"),
                None
            ),
            "fp1:00b11aa8e4d88b856ee44ce3f3ae683f01818d9331c68436bc1899f73b45be31"
        );
    }

    #[test]
    fn a_list_in_the_database_is_not_cached() {
        let db = model(
            "architecture = \"pdq\"\nhash_source = \"database\"\nlist = \"known\"\n\
             categories = { 1 = \"known\" }\n",
        );
        assert_eq!(
            output_fingerprint(&db, &ModelFiles::default(), None, DeviceKind::Cpu),
            None
        );
        // A file list says so or not: the same key.
        assert_eq!(
            fp(
                &model(&format!("{PDQ}hash_source = \"file\"\n")),
                &list("ab 1\n"),
                None
            ),
            fp(&model(PDQ), &list("ab 1\n"), None)
        );
    }

    #[test]
    fn output_settings_change_the_fingerprint() {
        let base_vit = fp(&model(VIT), &ModelFiles::default(), None);
        for change in [
            "architecture = \"siglip\"\nrepo = \"org/vit\"\n",
            "architecture = \"vit\"\nrepo = \"org/other\"\n",
            "revision = \"0123abc\"\n",
            "labels = [\"a\"]\n",
            "prompt_template = \"a photo of {}\"\n",
            "score_threshold = 0.4\n",
            "max_results = 3\n",
            "max_tokens = 64\n",
            "multi_label = false\n",
            "max_pixels = 1000\n",
            "min_confidence = 0.3\n",
            "trigger = { labels = [1] }\n",
            "trigger = { labels = [1], threshold = 0.9 }\n",
        ] {
            let toml = if change.starts_with("architecture") {
                change.to_string()
            } else {
                format!("{VIT}{change}")
            };
            assert_ne!(
                fp(&model(&toml), &ModelFiles::default(), None),
                base_vit,
                "{change}"
            );
        }
        // Each trigger field on its own.
        assert_ne!(
            fp(
                &model(&format!("{VIT}trigger = {{ labels = [1] }}\n")),
                &ModelFiles::default(),
                None
            ),
            fp(
                &model(&format!("{VIT}trigger = {{ labels = [2] }}\n")),
                &ModelFiles::default(),
                None
            ),
        );

        let files = list("ab 1\n");
        let base_pdq = fp(&model(PDQ), &files, None);
        for change in [
            "max_distance = 10\n",
            "min_quality = 10\n",
            "match_rotations = true\n",
            "match_rotations = false\n",
            "emit_hashes = true\n",
            "emit_hashes = false\n",
        ] {
            assert_ne!(
                fp(&model(&format!("{PDQ}{change}")), &files, None),
                base_pdq,
                "{change}"
            );
        }
        // An explicit default isn't taken for an unset one.
        assert_ne!(
            fp(
                &model(&format!("{PDQ}match_rotations = true\n")),
                &files,
                None
            ),
            fp(
                &model(&format!("{PDQ}match_rotations = false\n")),
                &files,
                None
            ),
        );
        let other_categories = PDQ.replace("1 = \"known\"", "1 = \"other\"");
        assert_ne!(fp(&model(&other_categories), &files, None), base_pdq);
        // The files' contents.
        assert_ne!(fp(&model(PDQ), &list("ab 2\n"), None), base_pdq);
        let siglip = "architecture = \"siglip\"\nrepo = \"org/s\"\ntaxonomy_file = \"/t.toml\"\n";
        let taxonomy = |text: &str| ModelFiles {
            taxonomy: Some(Arc::from(text)),
            hash_list: None,
        };
        assert_ne!(
            fp(&model(siglip), &taxonomy("a"), None),
            fp(&model(siglip), &taxonomy("b"), None)
        );

        // The strategy's contents.
        let s = strategy(SAMPLING);
        let with = fp(&model(VIT), &ModelFiles::default(), Some(&s));
        assert_ne!(with, base_vit);
        for change in [
            "aggregation = \"max\"\n",
            "early_exit = true\n",
            "confirm = 2\n",
            "confirm_window = 5.0\n",
            "max_frames = 10\n",
        ] {
            let s = strategy(&format!("{change}{SAMPLING}"));
            assert_ne!(
                fp(&model(VIT), &ModelFiles::default(), Some(&s)),
                with,
                "{change}"
            );
        }
        for sampling in [
            SAMPLING.replace("fps = 1.0", "fps = 2.0"),
            SAMPLING.replace("fps = 1.0", "count = 8"),
            format!("{SAMPLING}random = true\n"),
        ] {
            let s = strategy(&sampling);
            assert_ne!(
                fp(&model(VIT), &ModelFiles::default(), Some(&s)),
                with,
                "{sampling}"
            );
        }

        // The batch size, for a scan that confirms its triggers.
        let confirming = strategy(&format!("confirm = 1\n{SAMPLING}"));
        assert_ne!(
            fp(
                &model(&format!("{VIT}max_concurrent = 1\n")),
                &ModelFiles::default(),
                Some(&confirming)
            ),
            fp(
                &model(&format!("{VIT}max_concurrent = 8\n")),
                &ModelFiles::default(),
                Some(&confirming)
            ),
        );
        assert_eq!(
            fp(
                &model(&format!("{VIT}max_concurrent = 1\n")),
                &ModelFiles::default(),
                Some(&s)
            ),
            fp(
                &model(&format!("{VIT}max_concurrent = 8\n")),
                &ModelFiles::default(),
                Some(&s)
            ),
            "without confirmation"
        );

        // The device, for a model the device computes.
        assert_ne!(
            output_fingerprint(&model(VIT), &ModelFiles::default(), None, DeviceKind::Cuda),
            Some(base_vit)
        );
    }

    #[test]
    fn other_settings_keep_the_fingerprint() {
        let base = fp(&model(VIT), &ModelFiles::default(), None);
        for change in [
            "enabled = true\n",
            "keep_in_memory = true\n",
            // No scan confirms anything: the batch size changes nothing.
            "max_concurrent = 7\n",
            "timeout = 5\n",
            "max_pending = 3\n",
            "priority = 9\n",
            "video_strategy = \"s\"\n",
        ] {
            assert_eq!(
                fp(
                    &model(&format!("{VIT}{change}")),
                    &ModelFiles::default(),
                    None
                ),
                base,
                "{change}"
            );
        }
        // A file at another path, with the same contents.
        let files = list("ab 1\n");
        assert_eq!(
            fp(
                &model(&PDQ.replace("/a/list.txt", "/b/other.txt")),
                &files,
                None
            ),
            fp(&model(PDQ), &files, None)
        );
        // pdq computes the same on any device.
        assert_eq!(
            output_fingerprint(&model(PDQ), &files, None, DeviceKind::Cuda),
            output_fingerprint(&model(PDQ), &files, None, DeviceKind::Cpu)
        );
    }

    #[test]
    fn an_unread_file_gives_no_fingerprint() {
        assert_eq!(
            output_fingerprint(&model(PDQ), &ModelFiles::default(), None, DeviceKind::Cpu),
            None
        );
    }
}
