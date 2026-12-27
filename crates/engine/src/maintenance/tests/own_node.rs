//! A main's row in `nodes`.

use std::sync::Arc;
use std::time::Instant;

use apollo_config::ModelConfig;
use apollo_storage::StorageError;
use apollo_storage::dto::{Node, NodeKind, SeenNode};
use apollo_storage::store::Storage;

use super::super::settings_hash::SettingsHash;
use super::fixture::{HOUR, Main, SECOND};
use crate::error::EngineError;
use crate::live::Live;
use crate::testing::config::JUDGED;
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::testing::{Logs, until, wait_within};

/// The one machine on the database.
async fn only(store: &dyn Storage) -> SeenNode {
    let mut nodes = store.nodes().await.unwrap();
    assert_eq!(nodes.len(), 1, "{nodes:?}");
    nodes.remove(0)
}

/// What the row of [`without_bert`] says.
const WITHOUT_BERT: &str = r#"{"judges":[],"models":["vit"]}"#;

/// The snapshot of [`JUDGED`] after a reload that took `bert` and the judge.
fn without_bert() -> Live {
    let without = TinyLive::new(JUDGED).rebuilt(|config| {
        config.judges.clear();
        config.models.get_mut("bert").unwrap().enabled = false;
    });
    without.unwrap()
}

fn row(process: &str) -> Node {
    Node {
        name: "main-a".into(),
        kind: NodeKind::Main,
        process: process.into(),
        room: None,
        version: None,
        settings_hash: None,
        address: None,
        models_json: None,
    }
}

#[tokio::test]
async fn a_main_writes_its_row_and_marks_it_at_a_stop() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let main = Main::new(scratch, "main-a", JUDGED);
        let store = scratch.store();
        main.node.start().await.unwrap();
        let seen = only(store.as_ref()).await;
        let expected = Node {
            version: Some(env!("CARGO_PKG_VERSION").into()),
            settings_hash: Some(SettingsHash::of(&main.live).into_string()),
            models_json: Some(r#"{"judges":["profiles"],"models":["bert","vit"]}"#.into()),
            ..row("main-a-1")
        };
        assert_eq!(seen.node, expected, "{name}");
        assert!(!seen.stopped, "{name}");

        main.node.stop().await;
        assert!(only(store.as_ref()).await.stopped, "{name}");
        // A write that comes later doesn't undo it.
        main.node.write().await.unwrap();
        assert!(only(store.as_ref()).await.stopped, "{name}");
    })
    .await;
}

#[tokio::test]
async fn the_row_is_written_every_10_s_with_what_the_main_can_run_then() {
    let scratch = Scratch::sqlite().await;
    let main = Main::new(&scratch, "main-a", JUDGED);
    main.node.start().await.unwrap();
    let writes = main.node.spawn();
    let put = |n: usize| main.calls("put_node") == n;
    let step = async |by| {
        // Its timer has to be set first.
        tokio::time::sleep(SECOND / 20).await;
        tokio::time::pause();
        tokio::time::advance(by).await;
        tokio::time::resume();
    };
    step(9 * SECOND).await;
    tokio::time::sleep(SECOND / 20).await;
    assert!(put(1));
    main.scheduler.set_live(Arc::new(without_bert())).await;
    step(SECOND).await;
    // Not so long that a slower timer runs out too.
    assert!(wait_within(2 * SECOND, || put(2)).await);
    let store = scratch.store();
    main.node.stop().await;
    let models = only(store.as_ref()).await.node.models_json;
    assert_eq!(models.as_deref(), Some(WITHOUT_BERT));
    step(10 * SECOND).await;
    assert!(wait_within(2 * SECOND, || writes.is_finished()).await);
    assert!(put(2));
}

#[tokio::test]
async fn a_main_doesnt_start_on_a_database_that_was_updated_since_it_opened_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let main = Main::new(scratch, "main-a", JUDGED);
        scratch.set_form(3).await;
        let error = main.node.start().await.unwrap_err();
        assert!(
            matches!(
                error,
                EngineError::Storage(StorageError::DatabaseTooNew { form: 3, known: 2 })
            ),
            "{name}: {error}"
        );
        // The row was there before the look, and keeps no newer Apollo away.
        let lines = main.gate.lines();
        let place = |call: &str| lines.iter().position(|line| line == call).unwrap();
        assert!(place("put_node") < place("check_form"), "{lines:?}");
        assert!(only(scratch.store().as_ref()).await.stopped, "{name}");
    })
    .await;
}

#[tokio::test]
async fn another_process_with_its_name_is_logged_once() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let store = scratch.store();
        let main = Main::new(scratch, "main-a", JUDGED);
        let (logs, _guard) = Logs::capture(tracing::Level::WARN);
        let warned = || logs.lines("another process").len();
        store.put_node(&row("old")).await.unwrap();
        scratch.set_last_seen("main-a", 31 * SECOND).await;
        main.node.start().await.unwrap();
        assert_eq!(warned(), 0, "{name}: it was gone");
        main.node.write().await.unwrap();
        assert_eq!(warned(), 0, "{name}: its own row");

        for (process, times) in [("other", 1), ("other", 1), ("third", 2)] {
            store.put_node(&row(process)).await.unwrap();
            main.node.write().await.unwrap();
            assert_eq!(warned(), times, "{name} {process}");
        }
        store.put_node(&row("fourth")).await.unwrap();
        store.stop_node("main-a", "fourth").await.unwrap();
        main.node.write().await.unwrap();
        assert_eq!(warned(), 2, "{name}: it has stopped");
    })
    .await;
}

#[tokio::test]
async fn a_stop_also_marks_a_row_that_a_late_write_took() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let store = scratch.store();
        let main = Main::new(scratch, "main-a", JUDGED);
        main.node.start().await.unwrap();
        store.put_node(&row("earlier")).await.unwrap();
        main.node.stop().await;
        let seen = only(store.as_ref()).await;
        assert_eq!(seen.node.process, "main-a-1", "{}", scratch.name());
        assert!(seen.stopped, "{}", scratch.name());
    })
    .await;
}

#[tokio::test]
async fn an_answer_that_fails_ends_the_contact() {
    let scratch = Scratch::sqlite().await;
    let main = Main::new(&scratch, "main-a", JUDGED);
    main.contact.connected_since(Instant::now() - HOUR);
    main.gate.fail_call("nodes", 0, 1);
    // The look for another process stops nothing.
    main.node.write().await.unwrap();
    assert_eq!(main.calls("put_node"), 1);
    assert!(!main.contact.settled(SECOND));
}

#[test]
fn the_settings_hash_follows_what_mains_share_and_nothing_else() {
    let tiny = TinyLive::new(JUDGED);
    let hash = |change: fn(&mut ModelConfig)| {
        let live = tiny.rebuilt(|config| change(config.models.get_mut("vit").unwrap()));
        SettingsHash::of(&live.unwrap())
    };
    let same = SettingsHash::of(&tiny.live);
    assert_eq!(hash(|_| {}), same);
    assert_eq!(hash(|vit| vit.timeout += 1), same);
    assert_eq!(hash(|vit| vit.max_concurrent += 1), same);
    let mut other = vec![same];
    other.push(hash(|vit| {
        vit.trigger = Some(apollo_config::TriggerConfig {
            labels: vec![1],
            threshold: 0.5,
        });
    }));
    other.push(hash(|vit| {
        vit.trigger = Some(apollo_config::TriggerConfig {
            labels: vec![1],
            threshold: 0.6,
        });
    }));
    let without_plans = tiny.rebuilt(|config| config.plans.clear()).unwrap();
    other.push(SettingsHash::of(&without_plans));
    let without_judges = tiny.rebuilt(|config| config.judges.clear()).unwrap();
    other.push(SettingsHash::of(&without_judges));
    for (n, hash) in other.iter().enumerate() {
        assert!(!other[..n].contains(hash), "change {n}");
    }
}

/// Where the models are, by path or address, stays out of the row. The hash is
/// one way, and has only letters and digits.
#[tokio::test]
async fn the_row_holds_no_path_and_no_text_of_a_policy() {
    let scratch = Scratch::sqlite().await;
    let main = Main::new(&scratch, "main-a", JUDGED);
    main.node.start().await.unwrap();
    let node = only(scratch.store().as_ref()).await.node;
    let hash = node.settings_hash.unwrap();
    assert!(hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()));
    let models = node.models_json.unwrap();
    for hidden in ["/", "\\", "profiles.toml", "harassment", "naked"] {
        assert!(!models.contains(hidden), "{hidden} in {models}");
    }
}

#[tokio::test]
async fn a_write_that_waited_for_a_reload_keeps_the_models_of_the_reload() {
    let scratch = Scratch::sqlite().await;
    let main = Main::new(&scratch, "main-a", JUDGED);
    main.start_node().await;
    let store = scratch.store();
    main.gate.hold_call("put_node");
    let calls = main.gate.calls();
    let reload = tokio::spawn({
        let (scheduler, live) = (main.scheduler.clone(), Arc::new(without_bert()));
        async move { scheduler.set_live(live).await }
    });
    assert!(wait_within(5 * SECOND, || main.gate.calls() >= calls + 2).await);
    let periodic = tokio::spawn({
        let node = Arc::clone(&main.node);
        async move { node.write().await }
    });
    // It waits for the reload's write by now.
    tokio::time::sleep(SECOND / 5).await;
    main.gate.release_call();
    reload.await.unwrap();
    periodic.await.unwrap().unwrap();
    let models = only(store.as_ref()).await.node.models_json;
    assert_eq!(models.as_deref(), Some(WITHOUT_BERT));
}

#[tokio::test]
async fn a_reload_whose_row_could_not_be_written_is_written_again_at_once() {
    let scratch = Scratch::sqlite().await;
    let main = Main::new(&scratch, "main-a", JUDGED);
    main.start_node().await;
    let writes = main.node.spawn();
    let store = scratch.store();
    main.gate.fail_call("put_node", 0, 2);
    let tries = main.calls("nodes");
    main.scheduler.set_live(Arc::new(without_bert())).await;
    let live = main.scheduler.live();
    assert!(live.worker("bert").is_err(), "in force all the same");
    // The reload's own, and one each second: the next look at the row would come
    // after 10 s. A timer that ran out before this one was served before it.
    tokio::time::sleep(5 * SECOND).await;
    let tried = || main.calls("nodes") >= tries + 3;
    assert!(wait_within(SECOND, tried).await);
    let row = async || only(store.as_ref()).await.node.models_json;
    assert!(until(async || row().await.as_deref() == Some(WITHOUT_BERT)).await);
    writes.abort();
}
