use std::collections::BTreeMap;
use std::time::Duration;

use apollo_domain::model::DeviceSpec;
use apollo_engine::dto::budget_status::BudgetStatus;
use apollo_engine::dto::engine_status::EngineStatus;
use apollo_engine::dto::model_status::ModelStatus;
use apollo_engine::{JudgeState, JudgeStatus, PlaceStatus};

use crate::status::dto::{Budget, DisabledPlan, Judge, Memory, Model, Place};

fn model_status(label: &str, device: Option<DeviceSpec>, path: Option<&str>) -> ModelStatus {
    ModelStatus {
        label: label.into(),
        repo: if path.is_some() {
            String::new()
        } else {
            "google/vit-base-patch16-224".into()
        },
        path: path.map(String::from),
        architecture: "vit".into(),
        enabled: device.is_some(),
        device,
        loaded: false,
        keep_in_memory: false,
        batch: 8,
        input_size: None,
        queued_jobs: 0,
        admitted: 0,
        loads: 0,
        classified: 0,
        last_used: None,
    }
}

fn engine_status() -> EngineStatus {
    EngineStatus {
        device: DeviceSpec::Auto,
        in_flight: 0,
        waiting: 0,
        max_pending: 0,
        bulk_in_flight: 0,
        bulk_waiting: 0,
        max_pending_bulk: 0,
        places: Vec::new(),
        memory_bytes: Some(3 << 30),
        max_memory_bytes: Some(8 << 30),
        models: vec![
            model_status("general", Some(DeviceSpec::Metal(0)), None),
            model_status("nsfw", Some(DeviceSpec::Cuda(1)), Some("/models/nsfw")),
            model_status("off", None, None),
        ],
        budgets: vec![
            BudgetStatus {
                name: "unified".into(),
                limit_bytes: Some(32 << 30),
                footprint_bytes: Some(3 << 30),
                metal_bytes: Some(1 << 30),
                metal_limit_bytes: Some(21 << 30),
                models: vec!["general".into()],
            },
            BudgetStatus {
                name: "cuda:1".into(),
                limit_bytes: None,
                footprint_bytes: None,
                metal_bytes: None,
                metal_limit_bytes: None,
                models: vec!["nsfw".into()],
            },
        ],
        blocklists: Vec::new(),
        judges: Vec::new(),
        disabled_plans: BTreeMap::from([
            ("zeta".to_string(), "second".to_string()),
            ("alpha".to_string(), "first".to_string()),
        ]),
        restart_required: Vec::new(),
        stored: None,
    }
}

#[test]
fn memory_takes_the_process_figures_and_every_budget() {
    let status = engine_status();
    let memory = Memory::from(&status);
    assert_eq!(memory.used_bytes, Some(3 << 30));
    assert_eq!(memory.limit_bytes, Some(8 << 30));
    assert_eq!(
        memory.budgets,
        [
            Budget {
                name: "unified".into(),
                limit_bytes: Some(32 << 30),
                footprint_bytes: Some(3 << 30),
                metal_bytes: Some(1 << 30),
                metal_limit_bytes: Some(21 << 30),
                models: vec!["general".into()],
            },
            Budget {
                name: "cuda:1".into(),
                limit_bytes: None,
                footprint_bytes: None,
                metal_bytes: None,
                metal_limit_bytes: None,
                models: vec!["nsfw".into()],
            },
        ]
    );
}

#[test]
fn a_model_takes_its_resolved_device_and_its_folder() {
    let models: Vec<Model> = engine_status()
        .models
        .into_iter()
        .map(Model::from)
        .collect();
    let fields: Vec<_> = models
        .iter()
        .map(|m| {
            (
                m.label.as_str(),
                m.device.as_deref(),
                m.repo.as_str(),
                m.path.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        fields,
        [
            (
                "general",
                Some("metal"),
                "google/vit-base-patch16-224",
                None
            ),
            ("nsfw", Some("cuda:1"), "", Some("/models/nsfw")),
            ("off", None, "google/vit-base-patch16-224", None),
        ]
    );
}

#[test]
fn disabled_plans_keep_their_reason_in_name_order() {
    assert_eq!(
        DisabledPlan::all_in(&engine_status()),
        [
            DisabledPlan {
                name: "alpha".into(),
                reason: "first".into(),
            },
            DisabledPlan {
                name: "zeta".into(),
                reason: "second".into(),
            },
        ]
    );
}

#[test]
fn a_judge_takes_its_state_as_text_and_the_reason_apart() {
    for (state, text, reason) in [
        (JudgeState::Ready, "ready", None),
        (JudgeState::Loading, "loading", None),
        (
            JudgeState::Unavailable("no list".into()),
            "unavailable",
            Some("no list"),
        ),
    ] {
        let status = JudgeStatus {
            name: "profiles".into(),
            state,
            policy_revision: Some("3f9a0c12".into()),
            warnings: vec!["likely wrong".into()],
            queued: 2,
            unfinished: 5,
            max_queued: 64,
            running: 1,
            done: 7,
            failed: 4,
            cancelled: 2,
            deadline_misses: 3,
        };
        assert_eq!(
            Judge::from(status),
            Judge {
                name: "profiles".into(),
                state: text.into(),
                reason: reason.map(String::from),
                policy_revision: Some("3f9a0c12".into()),
                warnings: vec!["likely wrong".into()],
                queued: 2,
                unfinished: Some(5),
                max_queued: 64,
                running: 1,
                deadline_misses: 3,
            }
        );
    }
}

#[test]
fn a_place_takes_its_numbers_and_the_age_in_whole_seconds() {
    for (oldest_age, oldest_secs) in [(None, None), (Some(Duration::from_millis(1900)), Some(1))] {
        let status = PlaceStatus {
            name: "any",
            interactive: 2,
            bulk: 1,
            oldest_age,
        };
        assert_eq!(
            Place::from(status),
            Place {
                name: "any".into(),
                interactive: 2,
                bulk: 1,
                oldest_secs,
            }
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_queue_and_the_bulk_work_show_their_limits_and_the_run_slots() {
    use std::sync::Arc;
    use std::time::SystemTime;

    use apollo_config::Config;

    use crate::status::{ServerInfo, StatusReport};

    let dir = tempfile::tempdir().unwrap();
    let toml = format!(
        "[app]\ncache_dir = \"{}\"\nmax_concurrent = 3\nmax_pending = 7\nmax_pending_bulk = 9\n[database.sqlite]\npath = \"{}\"\n",
        dir.path().display(),
        dir.path().join("apollo.db").display()
    );
    let config = toml.parse::<Config>().unwrap();
    let storage = apollo_storage::store::open(&config.database).await.unwrap();
    let engine =
        apollo_engine::testing::offline_engine::offline_engine(Arc::new(config), storage, None)
            .unwrap();
    let mut load = engine.lifecycle().subscribe_load();
    load.wait_for(|l| l.sampled_at.is_some()).await.unwrap();
    let info = ServerInfo {
        started_at: SystemTime::now(),
        listen: "127.0.0.1:0".into(),
        tls: false,
        mutual_tls: false,
        auth: false,
        config_file: None,
        database: "sqlite".into(),
        log_file: None,
    };

    let report = StatusReport::from_engine(&engine, &info).await;
    assert_eq!(
        (
            report.queue.slots_total,
            report.queue.slots_busy,
            report.queue.slots_waiting
        ),
        (3, 0, 0)
    );
    let places: Vec<_> = report.places.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(places, ["any", "main"]);
    let text = report.render(SystemTime::now(), None);
    let work = "
queue      0 interactive items running here, 0 waiting (limit 7); 0 of 3 slots busy with them, 0 waiting
bulk       0 items running here, 0 waiting (limit 9); 0 of 3 slots busy with them and judges, 0 waiting
";
    assert!(text.contains(work), "{work:?} in\n{text}");
}
