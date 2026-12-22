use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::Label;
use apollo_domain::cancel::CancelToken;
use apollo_domain::model::DeviceSpec;
use apollo_domain::task::WorkClass;

use super::StatusReader;
use crate::Lifecycle;
use crate::admission::Admission;
use crate::blocklist::Blocklists;
use crate::dto::engine_status::EngineStatus;
use crate::error::{EngineError, Overload};
use crate::ext::ConfigExt;
use crate::metrics::{EngineMetrics, Metrics};
use crate::models::Platform;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;

/// `vit` and `hash` on the inherited `[app].device = "cpu"` (pdq by the
/// table), `ocr` on its own `auto`, and `off` disabled; plan `classify`.
const MODELS: &str = r#"
    [app]
    device = "cpu"

    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [models.ocr]
    architecture = "paddleocr_vl"
    path = "{models}/ocr"
    device = "auto"
    max_tokens = 6

    [models.hash]
    architecture = "pdq"
    hash_list = "{models}/pdq.txt"
    categories = { 1 = "known", 2 = "other" }
    max_distance = 256
    min_quality = 0

    [models.off]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    enabled = false

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]
"#;

/// `tagger`, a repo model whose labels are pending, gates plan `gated` on
/// its label 2; plan `open` runs `vit` alone.
const PENDING: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [models.tagger]
    architecture = "vit"
    repo = "example/tagger"

    [[plans.gated.stages]]
    steps = [{ model = "tagger", stop_if = { labels = [2], threshold = 0.5 } }]
    [[plans.gated.stages]]
    steps = [{ model = "vit" }]

    [[plans.open.stages]]
    steps = [{ model = "vit" }]
"#;

fn status(tiny: &TinyLive, admission: &Admission) -> crate::dto::engine_status::EngineStatus {
    StatusReader::new(
        &tiny.live,
        admission,
        &Blocklists::default(),
        &Metrics::new(),
    )
    .read()
}

#[test]
fn status_shows_each_model_s_resolved_device_and_the_configured_default() {
    let tiny = TinyLive::new(MODELS);
    let status = status(&tiny, &Admission::default());

    assert_eq!(status.device, DeviceSpec::Cpu);
    let device = |label: &str| {
        status
            .models
            .iter()
            .find(|m| m.label == label)
            .unwrap_or_else(|| panic!("no status of {label}"))
            .device
    };
    assert_eq!(device("vit"), Some(DeviceSpec::Cpu));
    assert_eq!(device("hash"), Some(DeviceSpec::Cpu));
    // `auto` shows where it went: Metal on a Mac with Metal, else the CPU.
    let ocr = device("ocr").unwrap();
    assert!(
        matches!(
            ocr,
            DeviceSpec::Cpu | DeviceSpec::Metal(0) | DeviceSpec::Cuda(0)
        ),
        "{ocr}"
    );
    let opened = tiny.live.workers.get("ocr").unwrap();
    assert_eq!(
        opened.device().device().unwrap().is_metal(),
        ocr == DeviceSpec::Metal(0)
    );
    // A disabled model has no worker and no device.
    let off = status.models.iter().find(|m| m.label == "off").unwrap();
    assert!(!off.enabled);
    assert_eq!(off.device, None);
}

#[test]
fn status_shows_a_path_model_s_folder() {
    let tiny = TinyLive::new(MODELS);
    let status = status(&tiny, &Admission::default());
    let vit = status.models.iter().find(|m| m.label == "vit").unwrap();
    assert_eq!(vit.repo, "");
    let path = vit.path.as_deref().unwrap();
    assert_eq!(Some(path), tiny.live.config.models["vit"].path.as_deref());
    assert!(path.ends_with("/vit"), "{path}");
    let hash = status.models.iter().find(|m| m.label == "hash").unwrap();
    assert_eq!(hash.path, None);
}

#[test]
fn status_lists_one_budget_per_pool_with_its_limit_and_footprint() {
    let tiny = TinyLive::new(MODELS);
    let status = status(&tiny, &Admission::default());
    let ocr_on_metal = tiny
        .live
        .workers
        .get("ocr")
        .unwrap()
        .device()
        .spec()
        .is_some_and(|d| matches!(d, DeviceSpec::Metal(_)));

    match Platform::current() {
        Platform::AppleSilicon => {
            assert_eq!(status.budgets.len(), 1, "{:?}", status.budgets);
            let unified = &status.budgets[0];
            assert_eq!(unified.name, "unified");
            // Every model with a worker, in label order.
            assert_eq!(unified.models, ["hash", "ocr", "vit"]);
            assert_eq!(unified.metal_limit_bytes.is_some(), ocr_on_metal);
            assert_eq!(unified.metal_bytes.is_some(), ocr_on_metal);
        }
        Platform::LinuxOrIntelMac => {
            let cpu = &status.budgets[0];
            assert_eq!(cpu.name, "cpu");
            assert!(cpu.models.contains(&"vit".to_string()), "{:?}", cpu.models);
            assert!(cpu.models.contains(&"hash".to_string()), "{:?}", cpu.models);
            assert_eq!(cpu.metal_bytes, None);
        }
    }
    let first = &status.budgets[0];
    let limit = first.limit_bytes.expect("the RAM is read");
    let footprint = first.footprint_bytes.expect("the footprint is read");
    assert!(footprint > 0 && footprint < limit, "{footprint} of {limit}");
}

#[tokio::test]
async fn max_memory_stays_the_runtime_gate_and_a_budget_refuses_no_load() {
    let tiny = TinyLive::new(&MODELS.replace(
        "device = \"cpu\"\n",
        "device = \"cpu\"\nmax_memory = \"1mb\"\n",
    ));
    let admission = Admission::default();
    let before = status(&tiny, &admission);
    let budget = &before.budgets[0];
    assert_eq!(budget.limit_bytes, Some(1 << 20));
    assert!(budget.footprint_bytes.unwrap() > 1 << 20);

    // Over its budget, a model still loads.
    let vit = tiny.live.workers.get("vit").unwrap();
    vit.ensure_loaded(&CancelToken::new()).await.unwrap();
    let after = status(&tiny, &admission);
    let loaded = after.models.iter().find(|m| m.label == "vit").unwrap();
    assert!(loaded.loaded);
    assert_eq!(loaded.loads, 1);

    // Submissions are what `max_memory` refuses.
    let refused = admission
        .admit(&tiny.live, WorkClass::Interactive, &["vit".to_string()])
        .err();
    assert!(
        matches!(
            refused,
            Some(EngineError::Overloaded {
                reason: Overload::Memory,
                ..
            })
        ),
        "{refused:?}"
    );
}

#[test]
fn status_counts_the_tasks_admitted_overall_and_per_model() {
    let tiny = TinyLive::new(MODELS);
    let admission = Admission::default();
    let reservation = admission
        .admit(&tiny.live, WorkClass::Interactive, &["vit".to_string()])
        .unwrap();
    admission.hold("t1", reservation);
    let status = status(&tiny, &admission);
    assert_eq!(status.in_flight, 1);
    let vit = status.models.iter().find(|m| m.label == "vit").unwrap();
    assert_eq!(vit.admitted, 1);
    let ocr = status.models.iter().find(|m| m.label == "ocr").unwrap();
    assert_eq!(ocr.admitted, 0);

    admission.release("t1");
    assert_eq!(self::status(&tiny, &admission).in_flight, 0);
}

#[test]
fn status_names_a_plan_a_failed_stop_if_check_disabled() {
    let tiny = TinyLive::new(PENDING);
    assert!(
        status(&tiny, &Admission::default())
            .disabled_plans
            .is_empty()
    );

    // The repo's labels arrive without label 2.
    let labels = Label::indexed(&["a".to_string(), "b".to_string()]);
    tiny.live
        .catalog
        .labels_arrived(&["tagger".parse().unwrap()], &labels);
    let status = status(&tiny, &Admission::default());
    assert_eq!(status.disabled_plans.keys().collect::<Vec<_>>(), ["gated"]);
    let reason = &status.disabled_plans["gated"];
    assert!(reason.contains("tagger"), "{reason}");
}

#[test]
fn status_reports_the_restart_only_keys_a_reload_kept() {
    let mut tiny = TinyLive::new(MODELS);
    let mut changed = Config::clone(&tiny.live.config);
    changed.app.device = DeviceSpec::Metal(0);
    changed.inference.cpu_threads = Some(3);
    let (_, kept) = changed.keep_restart_only(&tiny.live.config);
    // As the reload records it on the new snapshot.
    tiny.live.restart_required = kept;

    let status = status(&tiny, &Admission::default());
    assert_eq!(
        status.restart_required,
        ["app.device", "inference.cpu_threads"]
    );
    // The running default stays.
    assert_eq!(status.device, DeviceSpec::Cpu);
}

/// The metrics text of `tiny`'s status as the reader reads it.
async fn metrics_text(tiny: &TinyLive, status: &EngineStatus, blocklists: &Blocklists) -> String {
    let scratch = Scratch::sqlite().await;
    EngineMetrics::new(Lifecycle::new())
        .text_within(
            &tiny.live,
            status,
            &*scratch.store(),
            blocklists,
            Duration::from_secs(5),
        )
        .await
}

#[tokio::test]
async fn the_model_metrics_carry_each_model_s_device_and_the_budgets() {
    let tiny = TinyLive::new(MODELS);
    let admission = Admission::default();
    let (blocklists, counters) = (Blocklists::default(), Metrics::new());
    let reader = StatusReader::new(&tiny.live, &admission, &blocklists, &counters);
    let status = reader.read();
    let text = metrics_text(&tiny, &status, &blocklists).await;

    assert!(text.contains("# TYPE apollo_model_device gauge"), "{text}");
    assert!(
        text.contains("apollo_model_device{model=\"vit\",device=\"cpu\"} 1\n"),
        "{text}"
    );
    assert!(
        text.contains("apollo_model_device{model=\"hash\",device=\"cpu\"} 1\n"),
        "{text}"
    );
    let ocr = status
        .models
        .iter()
        .find(|m| m.label == "ocr")
        .and_then(|m| m.device)
        .unwrap();
    assert!(
        text.contains(&format!(
            "apollo_model_device{{model=\"ocr\",device=\"{ocr}\"}} 1\n"
        )),
        "{text}"
    );
    assert!(
        !text.contains("apollo_model_device{model=\"off\""),
        "{text}"
    );
    let budget = &status.budgets[0];
    assert!(
        text.contains(&format!(
            "apollo_memory_budget_limit_bytes{{budget=\"{}\"}} {}\n",
            budget.name,
            budget.limit_bytes.unwrap()
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "apollo_memory_budget_footprint_bytes{{budget=\"{}\"}}",
            budget.name
        )),
        "{text}"
    );
}

#[tokio::test]
async fn the_footprint_gauge_help_names_what_each_platform_measures() {
    let tiny = TinyLive::new(MODELS);
    let admission = Admission::default();
    let (blocklists, counters) = (Blocklists::default(), Metrics::new());
    let reader = StatusReader::new(&tiny.live, &admission, &blocklists, &counters);
    let text = metrics_text(&tiny, &reader.read(), &blocklists).await;
    let help = text
        .lines()
        .find(|line| line.starts_with("# HELP apollo_memory_budget_footprint_bytes "))
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("no footprint help in {text}"));
    assert!(help.contains("phys_footprint on macOS"), "{help}");
    assert!(help.contains("cpu on an Intel Mac"), "{help}");
    assert!(help.contains("resident set size on Linux"), "{help}");
}

#[test]
fn the_model_worker_started_log_shows_a_path_model_s_folder() {
    let (logs, _guard) = Logs::capture();
    // A test on another thread may register the log's callsite first, with
    // no subscriber of its own, and cache that nobody wants it: register it
    // here for sure, then ask every subscriber again.
    drop(TinyLive::new(MODELS));
    tracing::callsite::rebuild_interest_cache();
    let tiny = TinyLive::new(MODELS);
    let vit_path = tiny.live.config.models["vit"].path.clone().unwrap();

    let started = logs.lines("new-engine model worker started");
    let vit = started
        .iter()
        .find(|line| line.contains("model=vit"))
        .unwrap_or_else(|| panic!("no start line of vit: {started:?}"));
    assert!(vit.contains(&format!("path={vit_path}")), "{vit}");
    assert!(vit.contains("device=cpu"), "{vit}");
    let hash = started
        .iter()
        .find(|line| line.contains("model=hash"))
        .unwrap_or_else(|| panic!("no start line of hash: {started:?}"));
    assert!(!hash.contains("path="), "{hash}");
}

/// The log lines written on this thread while the guard lives.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn capture() -> (Self, tracing::subscriber::DefaultGuard) {
        let logs = Self::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        (logs, tracing::subscriber::set_default(subscriber))
    }

    fn lines(&self, containing: &str) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .filter(|line| line.contains(containing))
            .map(str::to_string)
            .collect()
    }
}

impl Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Logs {
    type Writer = Self;

    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}
