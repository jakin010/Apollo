//! The handle's reload.

use std::sync::atomic::Ordering;
use std::time::Duration;

use apollo_domain::TaskState;
use apollo_domain::slot::Slot;

use super::fixture::{Tiny, classify};
use crate::error::EngineError;
use crate::testing::config::CLASSIFY;
use crate::testing::store::Scratch;

const WAIT: Duration = Duration::from_secs(60);

/// [`CLASSIFY`] with the plan `second` on a second tiny vit, another port
/// and a webhook receiver.
const RELOADED: &str = r#"
    [app]
    port = 9999

    [webhook]
    url = "http://127.0.0.1:9/hook"

    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.second]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]
    [[plans.second.stages]]
    steps = [{ model = "second" }]
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_swaps_the_config_in_and_reports_the_restart_only_keys() {
    let tiny = Tiny::new();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let (engine, _sink) = tiny.engine(scratch, CLASSIFY).await;
        let running = engine.config();
        assert_eq!(engine.config_generation().0, 1, "{name}");

        let report = engine.reload(tiny.config(scratch, RELOADED)).await.unwrap();
        assert_eq!(report.generation, 2, "{name}");
        assert_eq!(report.models.added, ["second"], "{name}");
        assert_eq!(report.models.kept, ["vit"], "{name}");
        assert_eq!(report.restart_required, ["app.port", "webhook"], "{name}");
        let config = engine.config();
        assert_eq!(config.app.port, running.app.port, "{name}");
        assert_eq!(config.webhook, None, "{name}");
        assert!(config.models.contains_key("second"), "{name}");
        assert_eq!(engine.config_generation().0, 2, "{name}");
        assert_eq!(engine.status().restart_required, report.restart_required);

        // New tasks run on the new snapshot.
        let id = classify(&engine, "second", &[]).await;
        let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        let inspect = engine.inspect();
        let results = inspect.results(&id).await;
        let Slot::Unit { step, .. } = &results[0].0;
        assert_eq!(step.as_str(), "second", "{name}");
        inspect.idle().await;

        // A config the engine can't use is refused; the running one stays.
        let mut unknown = tiny.config(scratch, RELOADED);
        unknown.models.remove("second");
        let refused = engine.reload(unknown).await;
        assert!(
            matches!(refused, Err(EngineError::Config(_))),
            "{name}: {refused:?}"
        );
        let refused = engine.reload(tiny.config(scratch, "")).await;
        assert!(
            matches!(refused, Err(EngineError::Config(_))),
            "{name}: {refused:?}"
        );
        assert_eq!(engine.config_generation().0, 2, "{name}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_reload_leaves_the_idle_unload_timeout_as_it_was() {
    let tiny = Tiny::new();
    let scratch = Scratch::sqlite().await;
    let (engine, _sink) = tiny.engine(&scratch, CLASSIFY).await;
    let running = engine.inner.idle_ms.load(Ordering::Relaxed);

    // Valid, but its model's device doesn't open.
    let mut unusable = tiny.config(&scratch, CLASSIFY);
    unusable.app.idle_timeout += 1;
    unusable.models.get_mut("vit").unwrap().device = Some("cuda:99".into());
    let refused = engine.reload(unusable).await;
    assert!(
        matches!(refused, Err(EngineError::Config(_))),
        "{refused:?}"
    );
    assert_eq!(engine.inner.idle_ms.load(Ordering::Relaxed), running);
    engine.shutdown().await;
}
