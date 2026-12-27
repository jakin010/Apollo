use std::collections::{BTreeMap, BTreeSet};

use serde::de::DeserializeOwned;
use toml::{Table, Value};

use super::fixture::warnings;
use crate::testing::{FULL_POLICY, example_facts, facts_with, full_policy, pending};
use crate::{
    AbstainTable, AuditRatesTable, AuditTable, Compiled, CoverageTable, EvidenceTable, FloorTable,
    InjectionTable, LabelTable, MediaScreensTable, Policy, PolicyFile, RequireTable, ScreensTable,
    SetTable, StageTable, StepTable, StopIfTable, TextScreensTable, TierTable,
};

/// The keys a table accepts, from the error that lists them.
fn accepted<T: DeserializeOwned>() -> BTreeSet<String> {
    let Err(error) = toml::from_str::<T>("no_such_key = 1") else {
        panic!("an unknown key was accepted");
    };
    let (_, keys) = error.message().split_once("`, expected ").unwrap();
    keys.split('`')
        .skip(1)
        .step_by(2)
        .map(String::from)
        .collect()
}

/// Adds the keys of `table` and the tables in it, by path without indexes.
fn collect_keys(path: &str, table: &Table, keys: &mut BTreeMap<String, BTreeSet<String>>) {
    let used = keys.entry(path.to_string()).or_default();
    used.extend(table.keys().cloned());
    for (key, value) in table {
        let path = format!("{path}.{key}");
        let values = value.as_array().map_or(std::slice::from_ref(value), |v| v);
        for table in values.iter().filter_map(Value::as_table) {
            collect_keys(&path, table, keys);
        }
    }
}

#[test]
fn the_full_policy_uses_every_key() {
    let mut used = BTreeMap::new();
    collect_keys("", &FULL_POLICY.parse().unwrap(), &mut used);
    // The policy's own names, one of each type.
    let attributes = used.remove(".attributes").unwrap();
    assert_eq!(attributes.len(), 4);

    let accepted = [
        ("", accepted::<PolicyFile>()),
        (".coverage", accepted::<CoverageTable>()),
        (".screens", accepted::<ScreensTable>()),
        (".screens.text", accepted::<TextScreensTable>()),
        (".screens.text.stages", accepted::<StageTable>()),
        (".screens.text.stages.steps", accepted::<StepTable>()),
        (
            ".screens.text.stages.steps.stop_if",
            accepted::<StopIfTable>(),
        ),
        (".screens.image", accepted::<MediaScreensTable>()),
        (".screens.image.require", accepted::<RequireTable>()),
        (".screens.video", accepted::<MediaScreensTable>()),
        (".injection", accepted::<InjectionTable>()),
        (".tiers", accepted::<TierTable>()),
        (".audit", accepted::<AuditTable>()),
        (".audit.rates", accepted::<AuditRatesTable>()),
        (".sets", accepted::<SetTable>()),
        (".sets.abstain", accepted::<AbstainTable>()),
        (".sets.labels", accepted::<LabelTable>()),
        (".sets.labels.evidence", accepted::<EvidenceTable>()),
        (".sets.labels.floor", accepted::<FloorTable>()),
    ];
    // Its videos have no text, so their results have no `from`.
    let video = used.remove(".screens.video.require").unwrap();
    assert!(video.contains("model"));
    let accepted: BTreeMap<_, _> = accepted
        .into_iter()
        .map(|(path, keys)| (path.to_string(), keys))
        .collect();
    assert_eq!(used, accepted);
}

#[test]
fn the_full_policy_compiles_and_only_warns_of_the_cut() {
    let policy = full_policy();
    assert_eq!(policy.sets.len(), 3);
    let read = Policy::from_json(&policy.to_json()).unwrap();
    assert_eq!(read, policy);
    assert_eq!(
        warnings(FULL_POLICY, &example_facts()),
        [
            "sets[0].labels[3].evidence[0].model: model `toxicity` keeps its top 5 labels, which \
             can leave out `SEVERE_TOXICITY`, `THREAT`"
        ]
    );
}

#[test]
fn labels_without_evidence_are_listed_in_every_state() {
    let file: PolicyFile = FULL_POLICY.parse().unwrap();
    let waiting = file.compile(&facts_with("nsfw", pending), None);
    assert!(matches!(waiting, Ok(Compiled::Waiting(_))), "{waiting:?}");
    assert_eq!(
        file.labels_without_evidence(),
        [
            ("signals", "automated"),
            ("account_type", "business"),
            ("account_type", "person"),
        ]
    );
}

#[test]
fn a_required_model_is_stale_when_its_scan_acts_on_the_trigger() {
    let file: PolicyFile = FULL_POLICY.parse().unwrap();
    let stale = |facts| -> Vec<String> {
        let models = file.models_stale_on_trigger(&facts);
        models.iter().map(ToString::to_string).collect()
    };
    // `nsfw` is required twice, `scene` only of images.
    assert_eq!(stale(example_facts()), ["nsfw", "scene"]);
    assert_eq!(
        stale(facts_with("nsfw", |nsfw| nsfw.scan_from_trigger = false)),
        ["scene"]
    );
    assert_eq!(
        stale(facts_with("scene", |scene| scene.scan = None)),
        ["nsfw"]
    );

    // A text screen has no video scan to go stale.
    let spam = facts_with("spam", |spam| {
        spam.scan = example_facts()
            .get(&"nsfw".parse().unwrap())
            .and_then(|nsfw| nsfw.scan.clone());
        spam.scan_from_trigger = true;
    });
    assert_eq!(stale(spam), ["nsfw", "scene"]);
}
