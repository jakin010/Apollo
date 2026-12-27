use crate::status::dto::{Budget, Bulk, DisabledPlan, Load, Memory, Model, Queue, Tasks, Webhook};
use crate::status::{ReloadOutcome, StatusReport};

pub(super) fn sample() -> StatusReport {
    StatusReport {
        version: "1.0.0".into(),
        pid: 4242,
        started_at: 1_000_000,
        phase: Some("serving".into()),
        step: None,
        drained: Some(false),
        listen: "127.0.0.1:8080".into(),
        tls: true,
        mutual_tls: false,
        auth: true,
        config_file: Some("/etc/apollo/config.toml".into()),
        config_generation: Some(3),
        config_loaded_at: Some(1_000_000 + 7_880),
        database: "sqlite /var/lib/apollo/apollo.db".into(),
        log_file: None,
        device: "metal".into(),
        memory: Memory {
            used_bytes: Some(3 * 1024 * 1024 * 1024 / 2),
            limit_bytes: Some(4 * 1024 * 1024 * 1024),
            budgets: Vec::new(),
        },
        queue: Queue {
            items_in_flight: 3,
            items_waiting: Some(1),
            max_pending: 1024,
            slots_total: 20,
            slots_busy: 2,
            slots_waiting: 1,
        },
        bulk: Some(Bulk {
            items_in_flight: 1200,
            items_waiting: Some(40),
            max_pending: 5000,
            slots_busy: 10,
            slots_waiting: 50,
        }),
        places: Vec::new(),
        load: Some(Load {
            utilization: 0.42,
            weight: 60,
            degraded: Vec::new(),
            database: "n/a".into(),
        }),
        tasks: Some(Tasks {
            queued: 1,
            processing: 2,
            completed: 1204,
            failed: 3,
            cancelled: 7,
            deleted: 2,
        }),
        webhook: Some(Webhook {
            url: "https://hooks.example.com".into(),
            pending: Some(0),
        }),
        blocklists: Some(Vec::new()),
        judges: Vec::new(),
        models: vec![Model {
            label: "general".into(),
            repo: "google/vit-base-patch16-224".into(),
            path: None,
            architecture: "vit".into(),
            enabled: true,
            device: None,
            loaded: true,
            keep_in_memory: true,
            batch: 8,
            input_size: Some(224),
            queued_jobs: 0,
            loads: 1,
            classified: 12_402,
            last_used: Some(1_000_000 + 7_997),
        }],
        disabled_plans: Vec::new(),
    }
}

const GIB: u64 = 1024 * 1024 * 1024;

/// A report without slots and bulk work (an older server's), and models on their own
/// devices.
fn new_engine(device: &str, budgets: Vec<Budget>, models: Vec<Model>) -> StatusReport {
    let base = sample();
    StatusReport {
        device: device.into(),
        memory: Memory {
            budgets,
            ..base.memory.clone()
        },
        queue: Queue {
            items_waiting: None,
            slots_total: 0,
            slots_busy: 0,
            slots_waiting: 0,
            ..base.queue.clone()
        },
        bulk: None,
        models,
        ..base
    }
}

fn model(label: &str, device: Option<&str>) -> Model {
    Model {
        label: label.into(),
        device: device.map(String::from),
        ..sample().models[0].clone()
    }
}

/// Apple Silicon: `auto` by default, one unified budget with its Metal part,
/// a `path` model on the CPU and a plan a `stop_if` check disabled.
pub(super) fn mac_sample() -> StatusReport {
    let nsfw = Model {
        repo: String::new(),
        path: Some("/models/nsfw".into()),
        ..model("nsfw", Some("cpu"))
    };
    StatusReport {
        disabled_plans: vec![DisabledPlan {
            name: "gated".into(),
            reason: "stop_if `nsfw.porn > 2` names no score".into(),
        }],
        ..new_engine(
            "auto",
            vec![Budget {
                name: "unified".into(),
                limit_bytes: Some(32 * GIB),
                footprint_bytes: Some(3 * GIB / 2),
                metal_bytes: Some(GIB),
                metal_limit_bytes: Some(21 * GIB),
                models: vec!["general".into(), "nsfw".into()],
            }],
            vec![model("general", Some("metal")), nsfw],
        )
    }
}

/// Linux: the CPU budget and one CUDA ordinal, and a disabled model.
pub(super) fn linux_sample() -> StatusReport {
    let off = Model {
        enabled: false,
        loaded: false,
        ..model("off", None)
    };
    new_engine(
        "cuda:1",
        vec![
            Budget {
                name: "cpu".into(),
                limit_bytes: Some(16 * GIB),
                footprint_bytes: Some(2 * GIB),
                metal_bytes: None,
                metal_limit_bytes: None,
                models: vec!["ocr".into()],
            },
            Budget {
                name: "cuda:1".into(),
                limit_bytes: Some(24 * GIB),
                footprint_bytes: Some(6 * GIB),
                metal_bytes: None,
                metal_limit_bytes: None,
                models: vec!["general".into()],
            },
        ],
        vec![
            model("general", Some("cuda:1")),
            model("ocr", Some("cpu")),
            off,
        ],
    )
}

pub(super) fn outcome() -> ReloadOutcome {
    ReloadOutcome {
        generation: 2,
        added: vec!["ocr".into()],
        reloaded: vec![],
        kept: vec!["general".into()],
        removed: vec![],
        restart_required: vec!["app.port".into()],
        warnings: vec![],
    }
}
