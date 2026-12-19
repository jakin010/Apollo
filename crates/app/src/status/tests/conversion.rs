use std::collections::BTreeMap;

use apollo_domain::model::DeviceSpec;
use apollo_engine::dto::budget_status::BudgetStatus;
use apollo_engine::dto::engine_status::EngineStatus;
use apollo_engine::dto::model_status::ModelStatus;

use crate::status::dto::{Budget, DisabledPlan, Memory, Model};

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
        max_pending: 0,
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
