use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::sample::{linux_sample, mac_sample, sample};
use crate::status::StatusReport;
use crate::status::dto::Budget;
use crate::status::render::budget_line;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_000_000 + 8_000)
}

/// The cells of the models table row that starts with `label`.
fn row(text: &str, label: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.split("  ").map(str::trim).filter(|c| !c.is_empty()))
        .map(|cells| cells.map(String::from).collect::<Vec<_>>())
        .find(|cells| cells.first().map(String::as_str) == Some(label))
        .unwrap_or_else(|| panic!("no row {label} in\n{text}"))
}

#[test]
fn a_mac_shows_the_unified_budget_with_its_metal_part() {
    let text = mac_sample().render(now(), None);
    assert!(text.contains("\n  device     auto (default)\n"), "{text}");
    assert!(
        text.contains(
            "\n  memory     1.5 GiB used (limit 4.0 GiB)\n  budget     unified 1.5 GiB of 32.0 GiB; metal 1.0 GiB of 21.0 GiB — general, nsfw\n"
        ),
        "{text}"
    );
    assert_eq!(text.matches("budget").count(), 1, "{text}");
}

#[test]
fn models_show_their_device_and_a_path_model_its_folder() {
    let text = mac_sample().render(now(), None);
    assert_eq!(
        row(&text, "LABEL"),
        [
            "LABEL", "ARCH", "SOURCE", "STATE", "DEVICE", "INPUT", "QUEUE/BATCH", "CLASSIFIED",
            "LAST USED"
        ]
    );
    assert_eq!(
        row(&text, "general")[..5],
        [
            "general",
            "vit",
            "google/vit-base-patch16-224",
            "loaded (pinned)",
            "metal"
        ]
    );
    assert_eq!(
        row(&text, "nsfw")[..5],
        ["nsfw", "vit", "/models/nsfw", "loaded (pinned)", "cpu"]
    );
}

#[test]
fn a_disabled_plan_is_named_with_its_reason() {
    let text = mac_sample().render(now(), None);
    assert!(
        text.contains("\nplan       gated — disabled: stop_if `nsfw.porn > 2` names no score\n"),
        "{text}"
    );
}

#[test]
fn linux_shows_the_cpu_budget_and_one_per_cuda_ordinal() {
    let text = linux_sample().render(now(), None);
    assert!(text.contains("\n  device     cuda:1 (default)\n"), "{text}");
    assert!(
        text.contains(
            "\n  budget     cpu 2.0 GiB of 16.0 GiB — ocr\n  budget     cuda:1 6.0 GiB of 24.0 GiB — general\n"
        ),
        "{text}"
    );
    assert!(!text.contains("metal"), "{text}");
    assert!(!text.contains("plan "), "{text}");
    assert_eq!(row(&text, "general")[4], "cuda:1");
    assert_eq!(row(&text, "ocr")[4], "cpu");
    // A disabled model has no worker, so no device.
    assert_eq!(row(&text, "off")[3..5], ["disabled", "-"]);
}

#[test]
fn a_server_without_slots_shows_none() {
    let text = linux_sample().render(now(), None);
    assert!(
        text.contains("\nqueue      3 items in flight (limit 1,024)\n"),
        "{text}"
    );
}

#[test]
fn a_budget_shows_what_it_cannot_read_as_unknown() {
    let budget = |footprint_bytes, limit_bytes, metal_bytes| Budget {
        name: "unified".into(),
        limit_bytes,
        footprint_bytes,
        metal_bytes,
        metal_limit_bytes: None,
        models: Vec::new(),
    };
    assert_eq!(
        budget_line(&budget(None, None, None)),
        "unified unknown (limit unknown)"
    );
    assert_eq!(
        budget_line(&budget(Some(1024), None, Some(512))),
        "unified 1.0 KiB (limit unknown); metal 512 B (limit unknown)"
    );
    assert_eq!(
        budget_line(&budget(None, Some(2048), None)),
        "unified unknown of 2.0 KiB"
    );
}

#[test]
fn what_is_empty_is_left_out() {
    let text = sample().render(now(), None);
    for absent in ["budget", "plan ", "DEVICE", "/models"] {
        assert!(!text.contains(absent), "{absent:?} in\n{text}");
    }
}

#[test]
fn reports_from_older_servers_read_without_the_new_fields() {
    let mut json = serde_json::to_value(mac_sample()).unwrap();
    let fields = json.as_object_mut().unwrap();
    fields.remove("disabled_plans");
    fields["memory"].as_object_mut().unwrap().remove("budgets");
    for model in fields["models"].as_array_mut().unwrap() {
        let model = model.as_object_mut().unwrap();
        model.remove("device");
        model.remove("path");
    }
    let old: StatusReport = serde_json::from_value(json).unwrap();
    assert!(old.disabled_plans.is_empty());
    assert!(old.memory.budgets.is_empty());
    assert!(
        old.models
            .iter()
            .all(|m| m.device.is_none() && m.path.is_none())
    );
    let text = old.render(now(), None);
    assert!(
        !text.contains("DEVICE") && !text.contains("budget"),
        "{text}"
    );
}
