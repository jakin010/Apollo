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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use apollo_config::{ModelConfig, PipelineConfig, StrategyConfig};

    use crate::{DeviceKind, ModelConfigExt, ModelFiles, PipelineConfigExt};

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
        cfg.output_fingerprint(files, s, DeviceKind::Cpu).unwrap()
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
            db.output_fingerprint(&ModelFiles::default(), None, DeviceKind::Cpu),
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
            model(VIT).output_fingerprint(&ModelFiles::default(), None, DeviceKind::Cuda),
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
            model(PDQ).output_fingerprint(&files, None, DeviceKind::Cuda),
            model(PDQ).output_fingerprint(&files, None, DeviceKind::Cpu)
        );
    }

    #[test]
    fn an_unread_file_gives_no_fingerprint() {
        assert_eq!(
            model(PDQ).output_fingerprint(&ModelFiles::default(), None, DeviceKind::Cpu),
            None
        );
        assert_eq!(
            model(PDQ).config_revision(&ModelFiles::default(), None),
            None
        );
    }

    fn rev(cfg: &ModelConfig, files: &ModelFiles, s: Option<&StrategyConfig>) -> String {
        cfg.config_revision(files, s).unwrap()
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
            vit.output_fingerprint(&files, None, DeviceKind::Cuda),
            vit.output_fingerprint(&files, None, DeviceKind::Cpu)
        );
        for device in [DeviceKind::Cpu, DeviceKind::Cuda, DeviceKind::Metal] {
            let fp = vit.output_fingerprint(&files, None, device).unwrap();
            assert_ne!(fp, r, "a revision is not a fingerprint");
        }
        assert_eq!(vit.config_revision(&files, None), Some(r));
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
            db("known", 31).output_fingerprint(&files, None, DeviceKind::Cpu),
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
        let r = base.revision();
        assert!(r.starts_with("pl1:") && r.len() == 4 + 64, "{r}");
        // Written another way, the same pipeline: steps renumbered and listed
        // out of order, a step's models in another order, the gate naming
        // the step's only model, its labels in another order.
        let same = pipeline(
            "[[pipelines.p.steps]]\nmodel = [\"c\", \"b\"]\norder = 20\n\
             [[pipelines.p.steps]]\nmodel = \"a\"\norder = 10\n\
             stop_if = { model = \"a\", labels = [2, 1], threshold = 0.9 }\n",
        );
        assert_eq!(same.revision(), r);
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
            assert_ne!(pipeline(other).revision(), r, "{other}");
        }
    }
}
