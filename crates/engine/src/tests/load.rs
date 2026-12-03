use std::sync::Arc;
use std::time::Duration;

use crate::Engine;
use crate::testing::{Fixture, NSFW, PIPELINE, config_in, wait_within};

#[tokio::test]
async fn a_failed_preload_counts_as_attempted() {
    let dir = tempfile::tempdir().unwrap();
    let pinned = |name: &str| {
        let list = dir.path().join(format!("{name}.txt"));
        std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
        let toml = format!(
            "[models.{name}]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
             categories = {{ 1 = \"known\" }}\nkeep_in_memory = true\n",
            list.display()
        );
        (list, toml)
    };
    let (_, good) = pinned("good");
    let (list, gone) = pinned("gone");
    let config = config_in(&dir, &format!("{good}{gone}"));
    // Gone once the config is checked: that model's load fails.
    std::fs::remove_file(&list).unwrap();
    let storage = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), storage, None).unwrap();

    tokio::time::timeout(Duration::from_secs(10), engine.preloads_attempted())
        .await
        .expect("both pinned models tried to load");
    let loaded = |model: &str| engine.live().registry.get(model).unwrap().snapshot().loaded;
    assert!(loaded("good"));
    assert!(!loaded("gone"));
}

#[tokio::test]
async fn resumed_items_past_the_limit_count_as_full_load() {
    use crate::load::Sampler;
    use crate::{Database, Preload};

    let dir = tempfile::tempdir().unwrap();
    let config = config_in(
        &dir,
        &format!("[app]\nmax_pending = 2\n{NSFW}max_pending = 4\n"),
    );
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let engine = Engine::new(Arc::new(config), sqlite, None).unwrap();
    let lc = engine.lifecycle();
    // The first sample is there at once: idle, on SQLite.
    let load = lc.load();
    assert!(load.sampled_at.is_some());
    assert_eq!(
        (load.utilization, load.free(), load.database),
        (0.0, Some(2), Database::NotShared)
    );
    assert!(lc.ready_strict());
    assert_eq!(lc.weight(), 100);

    // Resumed items take their place whatever the limit: 3 of 2.
    let nsfw = ["nsfw".to_string()];
    let held: Vec<_> = (0..3).map(|_| engine.reserve_resumed(&nsfw)).collect();
    let snapshot = Sampler::default().sample(engine.load_inputs(None), tokio::time::Instant::now());
    assert_eq!(
        (snapshot.utilization, snapshot.free(), snapshot.weight(true)),
        (1.0, Some(0), 1)
    );
    assert_eq!(snapshot.degraded(), ["load"]);
    let model = &snapshot.models[0];
    assert_eq!(
        (
            model.label.as_str(),
            model.preload,
            model.admitted,
            model.max_pending
        ),
        ("nsfw", Preload::Lazy, 3, 4)
    );

    // The engine's own sampler has it within a second.
    assert!(wait_within(Duration::from_secs(2), || lc.load().utilization == 1.0).await);
    let text = engine.metrics_text().await;
    for line in [
        "apollo_utilization 1",
        "apollo_lb_weight 1",
        "apollo_degraded{reason=\"load\"} 1",
        "apollo_model_utilization{model=\"nsfw\"} 0.75",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
    drop(held);
}

#[tokio::test]
async fn a_reload_shows_in_the_load_sample() {
    let f = Fixture::with_config(PIPELINE).await;
    let mut config = (*f.engine.config()).clone();
    config.app.port += 1;
    f.engine.reload(config, None).await.unwrap();
    let lc = f.engine.lifecycle();
    assert!(
        wait_within(Duration::from_secs(2), || lc.load().generation == 2).await,
        "{:?}",
        lc.load()
    );
    assert_eq!(lc.load().restart_required, ["app.port"]);
}

#[tokio::test]
async fn a_reload_that_settles_the_last_loading_pinned_model_ends_the_wait() {
    // The model still loading is unpinned, then removed.
    for remove in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let pdq = |name: &str, pinned: bool| {
            let list = dir.path().join(format!("{name}.txt"));
            std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
            format!(
                "[models.{name}]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
                 categories = {{ 1 = \"known\" }}\nkeep_in_memory = {pinned}\n",
                list.display()
            )
        };
        let config = config_in(
            &dir,
            &format!("{}{}", pdq("slow", true), pdq("other", false)),
        );
        let storage = apollo_storage::open(&config.database).await.unwrap();
        // Its weights take as long as the test says.
        let held = crate::testing::HeldLoad::new("slow");
        let engine = crate::testing::engine_with_load_hook(
            Arc::new(config.clone()),
            storage,
            None,
            "n".into(),
            crate::Lifecycle::new(),
            held.hook(),
        );
        let waiting = tokio::spawn({
            let engine = engine.clone();
            async move { engine.preloads_attempted().await }
        });
        assert!(wait_within(Duration::from_secs(5), || held.held() == 1).await);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!waiting.is_finished(), "done while a pinned model loads");

        // Then nothing pinned is loading, though the old load goes on.
        let mut next = config.clone();
        if remove {
            next.models.remove("slow");
        } else {
            next.models.get_mut("slow").unwrap().keep_in_memory = false;
        }
        engine.reload(next, None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap_or_else(|_| panic!("still waiting after the reload (removed: {remove})"))
            .unwrap();
        held.release();
    }
}

#[tokio::test]
async fn the_sampler_reads_memory_only_with_a_cap() {
    for (max_memory, reads) in [("0", 0), ("4gb", 1)] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_in(&dir, NSFW);
        config.app.max_memory = max_memory.into();
        let storage = apollo_storage::open(&config.database).await.unwrap();
        let engine = Engine::new(Arc::new(config), storage, None).unwrap();
        let probed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let probe = {
            let probed = Arc::clone(&probed);
            move || {
                probed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Some(1 << 30)
            }
        };
        let inputs = engine.read_load(probe).await;
        assert_eq!(
            probed.load(std::sync::atomic::Ordering::SeqCst),
            reads,
            "max_memory = {max_memory}"
        );
        assert_eq!(inputs.memory.is_some(), reads > 0);
    }
}
