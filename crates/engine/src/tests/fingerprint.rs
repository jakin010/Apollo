//! What a task and its results record of the config they ran under: the
//! plan revision a task was stored with, and the `mr1` of each step's model.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::slot::Slot;
use apollo_domain::task::{RunProfile, StepState, WorkClass};
use apollo_domain::{MediaKind, TaskState};
use apollo_storage::dto::Update;

use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{GATED, PDQ, config_in};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::store::Scratch;

const WAIT: Duration = Duration::from_secs(60);

fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config
}

/// Runs the plan `plan` over a tiny image to its end; the task's id and
/// its results by step.
async fn run(engine: &Engine, plan: &str) -> (String, BTreeMap<String, Update>) {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, ppm(64, 64, 7))
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named(plan.into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    };
    let id = engine.classify(submission, None).await.unwrap().id;
    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
    let inspect = engine.inspect();
    inspect.idle().await;
    let results = inspect.results(&id).await;
    (id, by_step(results))
}

fn by_step(results: Vec<(Slot, Update)>) -> BTreeMap<String, Update> {
    results
        .into_iter()
        .map(|(Slot::Unit { step, .. }, update)| (step.to_string(), update))
        .collect()
}

fn mr1(engine: &Engine, model: &str) -> Option<String> {
    engine.live().workers.mr1(model).map(|mr1| mr1.to_string())
}

fn sr1(engine: &Engine, model: &str) -> Option<String> {
    engine.live().workers.sr1(model).map(|sr1| sr1.to_string())
}

/// [`PDQ`] with a trigger on `known` at `threshold`.
fn pdq(threshold: f32) -> String {
    PDQ.replace(
        "min_quality = 0\n",
        &format!("min_quality = 0\n    trigger = {{ labels = [1], threshold = {threshold} }}\n"),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_records_the_mr1_it_was_given_under_and_keeps_it_after_a_reload() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let engine = Engine::new(
            Arc::new(config(&folders, scratch, &pdq(0.5))),
            scratch.store(),
            None,
        )
        .unwrap();
        let first = mr1(&engine, "hash").unwrap();
        assert!(first.starts_with("mr1:"), "{name}: {first}");
        let (before, results) = run(&engine, "hash").await;
        assert_eq!(results["hash"].state, StepState::Done, "{name}");
        assert_eq!(results["hash"].mr1.as_deref(), Some(first.as_str()));

        // The trigger sets only what fired: neither key follows it.
        let cache_key = sr1(&engine, "hash");
        engine
            .reload(config(&folders, scratch, &pdq(0.9)))
            .await
            .unwrap();
        assert_eq!(mr1(&engine, "hash").as_deref(), Some(first.as_str()));
        assert_eq!(sr1(&engine, "hash"), cache_key, "{name}");

        // An output setting: new results carry another, the ones given before
        // keep theirs.
        let closer_toml = pdq(0.9).replace("max_distance = 256", "max_distance = 128");
        engine
            .reload(config(&folders, scratch, &closer_toml))
            .await
            .unwrap();
        let second = mr1(&engine, "hash").unwrap();
        assert_ne!(second, first, "{name}");
        assert_ne!(sr1(&engine, "hash"), cache_key, "{name}");
        let (_, after) = run(&engine, "hash").await;
        assert_eq!(after["hash"].mr1.as_deref(), Some(second.as_str()));
        let kept = by_step(engine.inspect().results(&before).await);
        assert_eq!(kept["hash"].mr1.as_deref(), Some(first.as_str()));

        // A scheduling setting leaves it as it was.
        let scheduled =
            closer_toml.replace("min_quality = 0\n", "min_quality = 0\n    timeout = 9\n");
        engine
            .reload(config(&folders, scratch, &scheduled))
            .await
            .unwrap();
        assert_eq!(mr1(&engine, "hash").as_deref(), Some(second.as_str()));
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_keeps_the_plan_revision_it_was_stored_with() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let engine = Engine::new(
        Arc::new(config(&folders, &scratch, GATED)),
        scratch.store(),
        None,
    )
    .unwrap();
    let revision = async |id: &str| engine.inspect().task(id).await.unwrap().revision;

    let (before, results) = run(&engine, "gated").await;
    let first = revision(&before).await;
    // Each step that ran, its model's mr1; a skipped one, none.
    assert_eq!(results["first"].state, StepState::Done);
    assert_eq!(results["first"].mr1, mr1(&engine, "first"));
    assert!(
        matches!(results["second"].state, StepState::Skipped(_)),
        "{:?}",
        results["second"]
    );
    assert_eq!(results["second"].mr1, None);

    // Another gate: another revision for new tasks, not for the one before.
    let regated = GATED.replace("threshold = 0.01", "threshold = 0.001");
    engine
        .reload(config(&folders, &scratch, &regated))
        .await
        .unwrap();
    let (after, results) = run(&engine, "gated").await;
    let second = revision(&after).await;
    assert_ne!(second, first);
    assert_eq!(results["first"].mr1, mr1(&engine, "first"));
    assert_eq!(revision(&before).await, first);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_models_mr1_follows_its_configured_labels_from_either_key() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let path = folders.dir().join("labels.json");
    let file = format!("labels_file = {:?}\n", path.display().to_string());
    let normal_nsfw = "id2label = { 0 = \"normal\", 1 = \"nsfw\" }\n";
    let normal_porn = "id2label = { 0 = \"normal\", 1 = \"porn\" }\n";
    // A Hub model: its labels come from the config or its repo, not a folder.
    let toml = |keys: &str| {
        let model = format!("[models.nsfw]\narchitecture = \"vit\"\nrepo = \"test/nsfw\"\n{keys}");
        config(&folders, &scratch, &model)
    };
    let engine = Engine::new(Arc::new(toml("")), scratch.store(), None).unwrap();
    let revision = |engine: &Engine| mr1(engine, "nsfw").unwrap();
    let unlabelled = revision(&engine);

    // A `config.json` as `labels_file`: its `id2label` counts, nothing else.
    std::fs::write(
        &path,
        r#"{"id2label": {"0": "normal", "1": "nsfw"}, "hidden_size": 768}"#,
    )
    .unwrap();
    engine.reload(toml(&file)).await.unwrap();
    let from_file = revision(&engine);
    assert_ne!(from_file, unlabelled);
    std::fs::write(
        &path,
        r#"{"id2label": {"0": "normal", "1": "nsfw"}, "hidden_size": 1024}"#,
    )
    .unwrap();
    engine.reload(toml(&file)).await.unwrap();
    assert_eq!(revision(&engine), from_file);

    // The same names inline: the same mr1.
    engine.reload(toml(normal_nsfw)).await.unwrap();
    assert_eq!(revision(&engine), from_file);

    // Other names inline: another mr1, which the file they override doesn't
    // change, not even when it is gone.
    engine
        .reload(toml(&format!("{normal_porn}{file}")))
        .await
        .unwrap();
    let renamed = revision(&engine);
    assert_ne!(renamed, from_file);
    std::fs::remove_file(&path).unwrap();
    engine
        .reload(toml(&format!("{normal_porn}{file}")))
        .await
        .unwrap();
    assert_eq!(revision(&engine), renamed);

    // The file's own names, once it alone gives them.
    std::fs::write(&path, r#"{"0": "normal", "1": "porn"}"#).unwrap();
    engine.reload(toml(&file)).await.unwrap();
    assert_eq!(revision(&engine), renamed);
    std::fs::write(&path, r#"{"0": "normal", "1": "nsfw"}"#).unwrap();
    engine.reload(toml(&file)).await.unwrap();
    assert_eq!(revision(&engine), from_file);

    // Unset again: as before labels were configured.
    engine.reload(toml("")).await.unwrap();
    assert_eq!(revision(&engine), unlabelled);
    engine.shutdown().await;
}
