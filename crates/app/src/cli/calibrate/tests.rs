use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use apollo_config::Config;
use apollo_domain::Label;
use apollo_engine::Lifecycle;
use apollo_engine::testing::engine_with_load_hook;
use apollo_inference::testing::{
    REPO, add_to_cache, cache_with, tiny_vit_config, tiny_vit_weights,
};

use super::calibration_config::without_thresholds;
use super::dto::{LabelReport, Point};
use super::write::toml_threshold;
use super::{CalibrationConfig, Curve, Dataset, Kind, Labels, Report, Search};

#[test]
fn calibration_lifts_the_admission_limits() {
    // Every example is submitted before any is waited for.
    let config = "[app]\nmax_pending = 4\n[models.ocr]\narchitecture = \"vit\"\n\
    repo = \"a/b\"\nmax_pending = 2\n"
        .parse::<Config>()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = CalibrationConfig::new(&config, "ocr", dir.path(), Vec::new())
        .unwrap()
        .0;
    assert_eq!(cfg.app.max_pending, 0);
    assert_eq!(cfg.models["ocr"].max_pending, 0);
    assert_eq!(cfg.app.max_memory_bytes(), None, "no memory cap");
}

#[test]
fn a_plan_naming_another_model_does_not_stop_calibration() {
    let config = "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"a/b\"\n\
    [models.ocr]\narchitecture = \"paddleocr_vl\"\nrepo = \"c/d\"\n\
    [[plans.read.stages]]\nsteps = [{ model = \"ocr\" }]\n"
        .parse::<Config>()
        .unwrap();
    config.validate().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = CalibrationConfig::new(&config, "nsfw", dir.path(), Vec::new())
        .unwrap()
        .0;
    assert!(cfg.plans.is_empty());
}

#[test]
fn a_model_matching_a_database_list_is_refused() {
    let config =
        "[models.hash]\narchitecture = \"pdq\"\nhash_source = \"database\"\nlist = \"known\"\n\
         categories = { 1 = \"known\" }\n"
            .parse::<Config>()
            .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let err = CalibrationConfig::new(&config, "hash", dir.path(), Vec::new())
        .err()
        .unwrap();
    assert!(
        err.to_string()
            .contains("matches against a blocklist in the database"),
        "{err}"
    );
}

#[test]
fn the_curve_counts_and_rates() {
    // Positives at 0.9 and 0.6; negatives at 0.7 and 0.1.
    let scored = [(0.9, true), (0.6, true), (0.7, false), (0.1, false)];
    let points = Curve::new(&scored, &Search::Exact.grid(&scored)).0;
    assert_eq!(
        points.len(),
        19,
        "no fine grid: no positive scores below 0.05"
    );
    let at = |t: f32| points.iter().find(|p| p.threshold == t).unwrap();

    let p = at(0.5);
    assert_eq!((p.tp, p.fp, p.fn_, p.tn), (2, 1, 0, 1));
    assert!((p.precision.unwrap() - 2.0 / 3.0).abs() < 1e-9);
    assert_eq!(p.recall, Some(1.0));
    assert_eq!(p.fpr, Some(0.5));

    let p = at(0.8);
    assert_eq!((p.tp, p.fp, p.fn_, p.tn), (1, 0, 1, 2));
    assert_eq!(p.precision, Some(1.0));
    // Exactly at the threshold counts as positive.
    assert_eq!(at(0.6).tp, 2);
    // Nothing at or above 0.95 is predicted positive: precision is undefined.
    assert_eq!(at(0.95).precision, None);

    // The search adds the examples' own scores. 0.75 is the lowest
    // threshold that leaves out the negative at 0.7. F1 is highest (0.8)
    // from 0.15 to 0.6 (at 0.1 the negative at 0.1 still counts), and the
    // lowest of those is chosen.
    let searched = Curve::new(&scored, &Search::Exact.candidates(&scored));
    assert_eq!(searched.recommend(0.95).unwrap().threshold, 0.75);
    let best = searched.best_f1().unwrap();
    assert!((best.f1.unwrap() - 0.8).abs() < 1e-9);
    assert_eq!(best.threshold, 0.15);
}

#[test]
fn low_scores_get_a_fine_grid_and_exact_recommendations() {
    // The positive scores 0.0061, negatives 0.0009 and 0.003.
    let scored = [(0.0061, true), (0.0009, false), (0.003, false)];
    let grid = Search::Exact.grid(&scored);
    assert_eq!(grid[0], 0.0001);
    assert_eq!(grid.len(), 8 + 19);
    let searched = Curve::new(&scored, &Search::Exact.candidates(&scored));
    // The lowest threshold that leaves out both negatives.
    assert_eq!(searched.recommend(0.95).unwrap().threshold, 0.005);
    assert_eq!(toml_threshold(0.0061234), 0.0061234);
}

#[test]
fn siglip_thresholds_are_searched_in_hundredths() {
    // Calibrated SigLIP scores: the positive 0.4, negatives 0.333 and 0.02.
    let scored = [(0.4, true), (0.333, false), (0.02, false)];
    assert_eq!(Search::Hundredths.grid(&scored).len(), 19, "no fine grid");
    let searched = Curve::new(&scored, &Search::Hundredths.candidates(&scored));
    // The lowest hundredth above the negative at 0.333, not 0.4 itself.
    let t = searched.recommend(0.95).unwrap().threshold;
    assert_eq!(toml_threshold(t), 0.34);
    let hundredths = |t: f32| ((t * 100.0).round() - t * 100.0).abs() < 1e-4;
    assert!(searched.0.iter().all(|p| hundredths(p.threshold)));
}

#[test]
fn labels_resolve_by_name_or_id() {
    let labels = Labels(vec![
        Label {
            id: 0,
            name: "normal".into(),
        },
        Label {
            id: 1,
            name: "nsfw".into(),
        },
    ]);
    assert_eq!(labels.resolve("nsfw").unwrap(), 1);
    assert_eq!(labels.resolve("0").unwrap(), 0);
    assert!(labels.resolve("7").is_err());
    assert!(labels.resolve("cat").is_err());
    // Unknown label set: any id goes.
    assert_eq!(Labels(Vec::new()).resolve("7").unwrap(), 7);
}

/// Log lines written into a shared buffer.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl LogBuffer {
    fn contains(&self, text: &str) -> bool {
        String::from_utf8_lossy(&self.0.lock().unwrap()).contains(text)
    }
}

impl std::io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn label_names_resolve_after_a_load_on_an_empty_cache() {
    // The engine's tasks log on this thread.
    let logs = LogBuffer::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let cache = cache_with(&[]);
    let config = format!(
        "[app]\ncache_dir = {:?}\n[models.m]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n",
        cache.path().display().to_string()
    )
    .parse::<Config>()
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cfg = CalibrationConfig::new(&config, "m", dir.path(), Vec::new())
        .unwrap()
        .0;
    let storage = apollo_storage::open(&cfg.database).await.unwrap();
    let files = (
        tiny_vit_config(r#", "id2label": {"0": "normal", "1": "nsfw"}"#),
        tiny_vit_weights(2),
    );
    let cache_dir = cache.path().to_path_buf();
    // The weights download, once the engine's label download, which goes
    // nowhere in tests, has failed and waits a minute to retry: only the
    // load can give the labels.
    let failed = logs.clone();
    let download = move |_: &str| {
        let started = Instant::now();
        while !failed.contains("could not download the labels") {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "no label download failed"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        add_to_cache(
            &cache_dir,
            &[
                ("config.json", &files.0),
                ("model.safetensors", &files.1),
                ("preprocessor_config.json", b"{}"),
            ],
        );
    };
    let engine = engine_with_load_hook(
        Arc::new(cfg),
        storage,
        None,
        "node".into(),
        Lifecycle::new(),
        download,
    );

    let labels = Labels::load(&engine, "m").await.unwrap();
    assert_eq!(labels.resolve("nsfw").unwrap(), 1);
    assert_eq!(labels.name_of(0), "normal");
}

#[test]
fn datasets_load_from_directories_and_manifests() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (sub, file) in [
        ("nsfw", "a.jpg"),
        ("nsfw/more", "b.MP4"),
        ("negative", "c.png"),
        ("negative", "notes.md"),
        ("negative", "d.txt"),
    ] {
        std::fs::create_dir_all(root.join(sub)).unwrap();
        std::fs::write(root.join(sub).join(file), b"x").unwrap();
    }
    let Dataset { examples, skipped } = Dataset::load(root).unwrap();
    assert_eq!(skipped, 1);
    let got: Vec<(String, Kind, Vec<String>)> = examples
        .iter()
        .map(|e| {
            let name = e.path.file_name().unwrap().to_string_lossy().into_owned();
            (name, e.kind, e.labels.clone())
        })
        .collect();
    assert_eq!(
        got,
        [
            ("c.png".to_string(), Kind::Image, vec![]),
            ("d.txt".to_string(), Kind::Text, vec![]),
            ("a.jpg".to_string(), Kind::Image, vec!["nsfw".to_string()]),
            ("b.MP4".to_string(), Kind::Video, vec!["nsfw".to_string()]),
        ]
    );

    let manifest = root.join("set.jsonl");
    std::fs::write(
        &manifest,
        "# comment\n{\"path\": \"nsfw/a.jpg\", \"labels\": [\"nsfw\", 3]}\n\n{\"path\": \"/abs/x.webm\"}\n",
    )
    .unwrap();
    let Dataset { examples, skipped } = Dataset::load(&manifest).unwrap();
    assert_eq!(skipped, 0);
    assert_eq!(examples[0].path, root.join("nsfw/a.jpg"));
    assert_eq!(examples[0].labels, ["nsfw", "3"]);
    assert_eq!(examples[1].kind, Kind::Video);
    assert!(examples[1].labels.is_empty());
}

#[test]
fn thresholds_are_written_keeping_the_files_formatting() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        "[models.nsfw]\narchitecture = \"vit\"\nrepo = \"a/b\"\n# the trigger\ntrigger = { labels = [1], threshold = 0.85 }\n",
    )
    .unwrap();
    let cfg = Config::load_from(&config).unwrap().models["nsfw"].clone();
    let point = |t: f32| Point {
        threshold: t,
        tp: 1,
        fp: 0,
        fn_: 0,
        tn: 0,
        precision: Some(1.0),
        recall: Some(1.0),
        f1: Some(1.0),
        fpr: None,
    };
    let label = |id, t| LabelReport {
        id,
        name: format!("l{id}"),
        positives: 1,
        negatives: 0,
        points: vec![],
        best_f1: None,
        recommended: Some(point(t)),
    };
    let report = |labels| Report {
        model: "nsfw".into(),
        examples: 2,
        failed: 0,
        skipped: 0,
        target_precision: 0.95,
        labels,
        written: vec![],
    };
    // Label 0 is not a trigger label: only label 1's threshold counts.
    let written = report(vec![label(0, 0.3), label(1, 0.7)])
        .write_thresholds(&config, &cfg)
        .unwrap();
    assert_eq!(written.len(), 1);
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        text.contains("# the trigger\ntrigger = { labels = [1], threshold = 0.7 }"),
        "{text}"
    );

    // A model with neither a trigger nor a taxonomy has nothing to write.
    let mut plain = cfg.clone();
    plain.trigger = None;
    assert!(
        report(vec![label(1, 0.5)])
            .write_thresholds(&config, &plain)
            .is_err()
    );
}

#[test]
fn taxonomy_thresholds_are_stripped_for_scoring() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("t.toml");
    std::fs::write(
        &file,
        "[p]\nid = 1\n[p.c]\nid = 10\nprompts = [\"x\"]\nthreshold = 0.4\n",
    )
    .unwrap();
    let text = without_thresholds(&file).unwrap();
    assert!(!text.contains("threshold"), "{text}");
    assert!(text.contains("prompts = [\"x\"]"), "{text}");
}
