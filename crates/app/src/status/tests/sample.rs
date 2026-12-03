use crate::status::dto::{Load, Memory, Model, Queue, Tasks, Webhook};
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
        },
        queue: Queue {
            items_in_flight: 3,
            max_pending: 1024,
            slots_total: 20,
            slots_busy: 2,
            slots_waiting: 1,
        },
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
        models: vec![Model {
            label: "general".into(),
            repo: "google/vit-base-patch16-224".into(),
            architecture: "vit".into(),
            enabled: true,
            loaded: true,
            keep_in_memory: true,
            batch: 8,
            input_size: Some(224),
            queued_jobs: 0,
            loads: 1,
            classified: 12_402,
            last_used: Some(1_000_000 + 7_997),
        }],
    }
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
