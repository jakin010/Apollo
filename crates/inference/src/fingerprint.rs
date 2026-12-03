//! What a model's results depend on, hashed two ways.
//!
//! - The output fingerprint ([`output_fingerprint`]), the key its results are
//!   cached under. Two models with the same fingerprint give the same output
//!   for the same bytes, so they may share cached results (across restarts,
//!   and across instances sharing a database). It names what computes the
//!   numbers, so it differs between devices and CPUs.
//! - The config revision ([`config_revision`]), reported with each result, so
//!   a client can find the results given under an older config. The same
//!   settings, without what computes the numbers.
//!
//! And a pipeline's definition, hashed ([`pipeline_revision`]).

use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use apollo_config::{ModelConfig, PipelineConfig, PipelineStep, StopIf, StrategyConfig};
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
/// results cached before it can't tell that from a clean image. 2: it says
/// which list entry each match came from (`matches`); results cached
/// before it have none.
const PDQ_OUTPUT_VERSION: u32 = 2;

/// The version of what a `pdq` model's results say, part of its config
/// revisions in place of [`PDQ_OUTPUT_VERSION`]: that version when it last
/// changed what results say (1: `low_quality`), not when it only added to
/// them (2: `matches`), so a client isn't sent to check again results whose
/// predictions would come out the same.
const PDQ_RESULT_VERSION: u32 = 1;

/// The fingerprint of `cfg` with its `files` (as the worker loads them), its
/// video `strategy`, on `device`: `fp<OUTPUT_VERSION>:<sha-256 hex>`. Built
/// from the settings that change outputs only (scheduling settings —
/// `timeout`, `priority`, ... — file paths and the strategy's name are left
/// out), and what computes the numbers on `device`. `None` when its results aren't to
/// be cached: a file it names couldn't be read (the model can't load), or it
/// is a `pdq` model whose list is in the database (`hash_source =
/// "database"`), which changes under it.
pub fn output_fingerprint(
    cfg: &ModelConfig, files: &ModelFiles, strategy: Option<&StrategyConfig>, device: DeviceKind,
) -> Option<String> {
    if cfg.hash_source == Some(apollo_config::HashSource::Database) {
        return None;
    }
    let mut v = output_settings(cfg, files, strategy)?;
    if let Some(numerics) = numerics(cfg.architecture, device) {
        v.insert("numerics".into(), numerics.into());
    }
    if cfg.architecture == Architecture::Pdq {
        v.insert("pdq_output".into(), PDQ_OUTPUT_VERSION.into());
    }
    Some(format!("fp{OUTPUT_VERSION}:{}", digest(v)))
}

/// The version of the [`config_revision`] and [`pipeline_revision`] formats,
/// in their prefixes: bump it only when the same config would hash
/// differently (a key renamed, a value written another way).
const REVISION_VERSION: u32 = 1;

/// The config revision of `cfg` with its `files` and its video `strategy`:
/// `cfg<REVISION_VERSION>:<sha-256 hex>`, reported with each of its results
/// so a client can tell which were given under an older config. Built from
/// the same settings as [`output_fingerprint`], and Apollo's own output
/// version ([`OUTPUT_VERSION`]; for a `pdq` model also
/// [`PDQ_RESULT_VERSION`], not the version its cache follows), but not what
/// computes the numbers: two
/// instances with the same config get the same revision, whatever their
/// device or CPU. A `pdq` model whose list is in the database has one too:
/// its list's name is part of it (its contents change under it; a result
/// says which versions of the list it was matched against). The weights are
/// named by the configured `revision` as written, not the commit it
/// resolves to: pin it to a commit for the revision to follow weight
/// updates. `None` when a file it names couldn't be read (the model can't
/// load, so it gives no results).
pub fn config_revision(
    cfg: &ModelConfig, files: &ModelFiles, strategy: Option<&StrategyConfig>,
) -> Option<String> {
    let mut v = output_settings(cfg, files, strategy)?;
    v.insert("output".into(), OUTPUT_VERSION.into());
    if cfg.architecture == Architecture::Pdq {
        v.insert("pdq_output".into(), PDQ_RESULT_VERSION.into());
    }
    Some(format!("cfg{REVISION_VERSION}:{}", digest(v)))
}

/// The settings `cfg`'s outputs depend on, with its `files` (by their
/// contents) and its video `strategy`, as a JSON object without unset
/// settings: what both [`output_fingerprint`] and [`config_revision`] hash
/// (each adds the output versions it follows).
/// Scheduling settings (`timeout`, `priority`, ...), file paths and the
/// strategy's name are left out. `None` when a file it names couldn't be
/// read.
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
        // The list a `pdq` model matches against in the database (never in
        // a fingerprint: those models have none).
        "list": (*hash_source == Some(apollo_config::HashSource::Database))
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

/// The revision of a pipeline's definition: `pl<REVISION_VERSION>:<sha-256
/// hex>` of its steps in run order, each with its models, the model whose
/// text it classifies (`input`) and its gate (`stop_if`, naming the model it
/// checks). Not the step numbers (only their order counts), nor the order
/// models of a step are written in (they run together), nor the models' own
/// settings (each result carries its model's [`config_revision`]).
pub fn pipeline_revision(pipeline: &PipelineConfig) -> String {
    // Every field, so a new one can't be added without deciding whether it
    // changes what the pipeline does.
    let PipelineConfig { steps: _ } = pipeline;
    let steps: Vec<serde_json::Value> = pipeline
        .ordered_steps()
        .into_iter()
        .map(|step| {
            // `model` counts through `models()` (normalised), `order` through
            // the run order of `ordered_steps`.
            let PipelineStep {
                model: _,
                order: _,
                input,
                stop_if,
            } = step;
            let mut models = step.models().to_vec();
            models.sort();
            models.dedup();
            let stop_if = stop_if.as_ref().map(|stop| {
                // `model` counts through `gate_model()` (resolved).
                let StopIf {
                    model: _,
                    labels,
                    threshold,
                } = stop;
                let mut labels = labels.clone();
                labels.sort_unstable();
                labels.dedup();
                serde_json::json!({
                    "model": step.gate_model(),
                    "labels": labels,
                    "threshold": threshold,
                })
            });
            serde_json::json!({
                "models": models,
                "input": input,
                "stop_if": stop_if,
            })
        })
        .collect();
    let mut v = serde_json::json!({ "steps": steps });
    prune(&mut v);
    let serde_json::Value::Object(map) = v else {
        unreachable!("built as an object")
    };
    format!("pl{REVISION_VERSION}:{}", digest(map))
}

/// The sha-256 hex of `v` serialized: serde_json's map is ordered by key, so
/// this is canonical.
fn digest(v: serde_json::Map<String, serde_json::Value>) -> String {
    let bytes = serde_json::to_vec(&serde_json::Value::Object(v)).expect("a JSON value serializes");
    sha256_hex(&bytes)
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
        format!("[models.m]\n{toml}")
            .parse::<apollo_config::Config>()
            .unwrap()
            .models
            .remove("m")
            .unwrap()
    }

    fn strategy(toml: &str) -> StrategyConfig {
        format!("[models.m]\narchitecture = \"vit\"\nrepo = \"r\"\n[strategies.s]\n{toml}")
            .parse::<apollo_config::Config>()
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
            "fp1:7c19cfaa0867dd44f31d04605e594f2ba1483c4cf79451b74cdecb63426d14e4"
        );
        // A trigger, with the key it has always had.
        assert_eq!(
            fp(
                &model(&format!("{PDQ}trigger = {{ labels = [1] }}\n")),
                &list("ab 1\n"),
                None
            ),
            "fp1:dcf0e95c4b0865ae5fc2c2e6a62e402af38f63da2168da3b370baf82e6622327"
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
        assert_eq!(
            config_revision(&model(PDQ), &ModelFiles::default(), None),
            None
        );
    }

    fn rev(cfg: &ModelConfig, files: &ModelFiles, s: Option<&StrategyConfig>) -> String {
        config_revision(cfg, files, s).unwrap()
    }

    #[test]
    fn a_config_revision_is_stable() {
        // The same in every build, on every device: a client compares it with
        // the revisions stored with results. Bump REVISION_VERSION only when
        // the same config hashes differently, and expect this to move with
        // OUTPUT_VERSION and PDQ_RESULT_VERSION (not PDQ_OUTPUT_VERSION: the
        // pdq value is the same as before `matches` were added).
        assert_eq!(
            rev(&model(PDQ), &list("ab 1\n"), None),
            "cfg1:dce3de2ec92df3876867a4a27fa977167a94cd1e1ba88e61b7b0429c50fcf2ec"
        );
        // A model computed on the device, whatever this build's CPU features.
        assert_eq!(
            rev(&model(VIT), &ModelFiles::default(), None),
            "cfg1:0aada7424dbc1d19d2d687174db05e703b52fa5b305bbd29b0527bb2079f5acb"
        );
    }

    #[test]
    fn a_config_revision_leaves_out_the_device() {
        let vit = model(VIT);
        let files = ModelFiles::default();
        let r = rev(&vit, &files, None);
        assert!(r.starts_with("cfg1:") && r.len() == 5 + 64, "{r}");
        // The fingerprint names what computes the numbers; the revision does
        // not, so instances on other devices or CPUs agree on it.
        assert_ne!(
            output_fingerprint(&vit, &files, None, DeviceKind::Cuda),
            output_fingerprint(&vit, &files, None, DeviceKind::Cpu)
        );
        for device in [DeviceKind::Cpu, DeviceKind::Cuda, DeviceKind::Metal] {
            let fp = output_fingerprint(&vit, &files, None, device).unwrap();
            assert_ne!(fp, r, "a revision is not a fingerprint");
        }
        assert_eq!(config_revision(&vit, &files, None), Some(r));
    }

    #[test]
    fn output_settings_change_the_config_revision() {
        let base = rev(&model(VIT), &ModelFiles::default(), None);
        for change in [
            "revision = \"0123abc\"\n",
            "score_threshold = 0.4\n",
            "trigger = { labels = [1] }\n",
            "labels = [\"a\"]\n",
        ] {
            assert_ne!(
                rev(
                    &model(&format!("{VIT}{change}")),
                    &ModelFiles::default(),
                    None
                ),
                base,
                "{change}"
            );
        }
        // A trigger's threshold on its own.
        assert_ne!(
            rev(
                &model(&format!(
                    "{VIT}trigger = {{ labels = [1], threshold = 0.8 }}\n"
                )),
                &ModelFiles::default(),
                None
            ),
            rev(
                &model(&format!(
                    "{VIT}trigger = {{ labels = [1], threshold = 0.9 }}\n"
                )),
                &ModelFiles::default(),
                None
            ),
        );
        // The video strategy's contents, and the files' contents.
        assert_ne!(
            rev(
                &model(VIT),
                &ModelFiles::default(),
                Some(&strategy(SAMPLING))
            ),
            base
        );
        assert_ne!(
            rev(&model(PDQ), &list("ab 2\n"), None),
            rev(&model(PDQ), &list("ab 1\n"), None)
        );
    }

    #[test]
    fn other_settings_keep_the_config_revision() {
        let base = rev(&model(VIT), &ModelFiles::default(), None);
        for change in [
            "enabled = true\n",
            "keep_in_memory = true\n",
            "max_concurrent = 7\n",
            "timeout = 5\n",
            "max_pending = 3\n",
            "priority = 9\n",
            "video_strategy = \"s\"\n",
        ] {
            assert_eq!(
                rev(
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
            rev(
                &model(&PDQ.replace("/a/list.txt", "/b/other.txt")),
                &files,
                None
            ),
            rev(&model(PDQ), &files, None)
        );
    }

    #[test]
    fn a_list_in_the_database_has_a_config_revision() {
        let db = |list: &str, distance: u32| {
            model(&format!(
                "architecture = \"pdq\"\nhash_source = \"database\"\nlist = \"{list}\"\n\
                 categories = {{ 1 = \"known\" }}\nmax_distance = {distance}\n"
            ))
        };
        let files = ModelFiles::default();
        let known = rev(&db("known", 31), &files, None);
        // The list it is matched against, and its settings, change it.
        assert_ne!(rev(&db("other", 31), &files, None), known);
        assert_ne!(rev(&db("known", 20), &files, None), known);
        // Its results are still not cached.
        assert_eq!(
            output_fingerprint(&db("known", 31), &files, None, DeviceKind::Cpu),
            None
        );
    }

    fn pipeline(toml: &str) -> PipelineConfig {
        format!(
            "[models.a]\narchitecture = \"vit\"\nrepo = \"r\"\n\
             [models.b]\narchitecture = \"vit\"\nrepo = \"r\"\n\
             [models.c]\narchitecture = \"vit\"\nrepo = \"r\"\n{toml}"
        )
        .parse::<apollo_config::Config>()
        .unwrap()
        .pipelines
        .remove("p")
        .unwrap()
    }

    #[test]
    fn a_pipeline_revision_follows_its_steps() {
        let base = pipeline(
            "[[pipelines.p.steps]]\nmodel = \"a\"\norder = 1\n\
             stop_if = { labels = [1, 2], threshold = 0.9 }\n\
             [[pipelines.p.steps]]\nmodel = [\"b\", \"c\"]\norder = 2\n",
        );
        let r = pipeline_revision(&base);
        assert!(r.starts_with("pl1:") && r.len() == 4 + 64, "{r}");
        // Written another way, the same pipeline: steps renumbered and listed
        // out of order, a step's models in another order, the gate naming
        // the step's only model, its labels in another order.
        let same = pipeline(
            "[[pipelines.p.steps]]\nmodel = [\"c\", \"b\"]\norder = 20\n\
             [[pipelines.p.steps]]\nmodel = \"a\"\norder = 10\n\
             stop_if = { model = \"a\", labels = [2, 1], threshold = 0.9 }\n",
        );
        assert_eq!(pipeline_revision(&same), r);
        for other in [
            // Another threshold.
            "[[pipelines.p.steps]]\nmodel = \"a\"\norder = 1\n\
             stop_if = { labels = [1, 2], threshold = 0.8 }\n\
             [[pipelines.p.steps]]\nmodel = [\"b\", \"c\"]\norder = 2\n",
            // No gate.
            "[[pipelines.p.steps]]\nmodel = \"a\"\norder = 1\n\
             [[pipelines.p.steps]]\nmodel = [\"b\", \"c\"]\norder = 2\n",
            // Another order.
            "[[pipelines.p.steps]]\nmodel = [\"b\", \"c\"]\norder = 1\n\
             [[pipelines.p.steps]]\nmodel = \"a\"\norder = 2\n\
             stop_if = { labels = [1, 2], threshold = 0.9 }\n",
            // A model fewer.
            "[[pipelines.p.steps]]\nmodel = \"a\"\norder = 1\n\
             stop_if = { labels = [1, 2], threshold = 0.9 }\n\
             [[pipelines.p.steps]]\nmodel = \"b\"\norder = 2\n",
        ] {
            assert_ne!(pipeline_revision(&pipeline(other)), r, "{other}");
        }
    }
}
