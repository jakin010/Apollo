//! `NodeStore`: the machines on the database, one row per name.

use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Backend as Kind, DatabaseConfig};
use apollo_storage::StorageError;
use apollo_storage::dto::{Node, NodeKind, Room, SeenNode};
use apollo_storage::store::{Storage, open};
use apollo_storage::testing::{SqliteScratch, SurrealScratch};

use super::{Backend, on_every_backend};

const MINUTE: Duration = Duration::from_secs(60);

pub(crate) fn main_node(name: &str, process: &str) -> Node {
    Node {
        name: name.into(),
        kind: NodeKind::Main,
        process: process.into(),
        room: None,
        version: None,
        settings_hash: None,
        address: None,
        models_json: None,
    }
}

pub(crate) fn helper(name: &str, session: &str) -> Node {
    Node {
        kind: NodeKind::Helper {
            place: "gpu".parse().unwrap(),
        },
        ..main_node(name, session)
    }
}

fn with_room(node: Node, normal: u32) -> Node {
    Node {
        room: Some(Room {
            normal,
            ..Room::default()
        }),
        ..node
    }
}

/// The one machine on the database.
async fn only(store: &dyn Storage) -> SeenNode {
    let mut nodes = store.nodes().await.unwrap();
    assert_eq!(nodes.len(), 1, "{nodes:?}");
    nodes.remove(0)
}

/// Has the machine `name` last seen `ago` ago on the database's clock.
pub(crate) async fn seen_ago(backend: &Backend, name: &str, ago: Duration) {
    let secs = ago.as_secs();
    backend
        .execute(
            &format!(
                "UPDATE nodes SET last_seen = CAST(unixepoch('subsec') * 1000 AS INTEGER)
                     - {secs} * 1000 WHERE name = '{name}'"
            ),
            &format!("UPDATE nodes SET last_seen = time::now() - {secs}s WHERE name = '{name}'"),
        )
        .await;
}

/// Runs `body` once per backend with two stores of their own on one database.
async fn on_two_stores<F, Fut>(body: F)
where
    F: Fn(Arc<dyn Storage>, Arc<dyn Storage>) -> Fut,
    Fut: Future<Output = ()>,
{
    let sqlite = SqliteScratch::create().await;
    let config = DatabaseConfig {
        backend: Kind::Sqlite,
        sqlite: Some(sqlite.config()),
        ..Default::default()
    };
    body(open(&config).await.unwrap(), open(&config).await.unwrap()).await;

    let Some(surreal) = SurrealScratch::create().await else {
        return;
    };
    surreal
        .remove_after(async {
            let config = DatabaseConfig {
                backend: Kind::Surrealdb,
                surrealdb: Some(surreal.config()),
                ..Default::default()
            };
            body(open(&config).await.unwrap(), open(&config).await.unwrap()).await;
        })
        .await;
}

#[tokio::test]
async fn a_main_and_a_helper_read_back_as_they_were_written() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        let bare = main_node("main-b", "p1");
        let full = Node {
            room: Some(Room {
                normal: 1,
                bulk: 2,
                scoring: 3,
            }),
            version: Some("1.0.0".into()),
            settings_hash: Some("hash-1".into()),
            address: Some("main-a.example:50052".into()),
            models_json: Some(r#"{"models":["vit"],"judges":["spam"]}"#.into()),
            ..main_node("main-a", "p1")
        };
        let joined = Node {
            version: Some("1.0.0".into()),
            ..helper("gpu-1", "s1")
        };
        assert!(store.put_node(&bare).await.unwrap(), "{}", backend.name);
        assert!(store.put_node(&full).await.unwrap(), "{}", backend.name);
        store.join_node(&joined).await.unwrap();

        let nodes = store.nodes().await.unwrap();
        for seen in &nodes {
            assert!(!seen.stopped && !seen.is_gone(), "{seen:?}");
            assert!(seen.unseen_for < MINUTE, "{seen:?}");
        }
        let nodes: Vec<Node> = nodes.into_iter().map(|seen| seen.node).collect();
        assert_eq!(nodes, [joined.clone(), full, bare.clone()]);

        // A later write replaces what the machine said, also by nothing.
        let later = with_room(joined, 4);
        assert!(store.put_node(&later).await.unwrap());
        let main = main_node("main-a", "p1");
        assert!(store.put_node(&main).await.unwrap());
        let nodes = store.nodes().await.unwrap();
        let nodes: Vec<Node> = nodes.into_iter().map(|seen| seen.node).collect();
        assert_eq!(nodes, [later, main, bare], "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_row_that_cant_be_decoded_isnt_reported_as_a_failed_database() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        for surreal in [
            "UPDATE nodes SET last_seen = NONE",
            "UPDATE nodes SET last_seen = 'x'",
            "UPDATE nodes SET process = NONE",
        ] {
            let node = main_node("main-a", "p1");
            assert!(store.put_node(&node).await.unwrap(), "{}", backend.name);
            backend
                .execute("UPDATE nodes SET stopped = 'x'", surreal)
                .await;
            let error = store.nodes().await.unwrap_err();
            let undecodable = matches!(error, StorageError::Undecodable(_));
            assert!(undecodable, "{} {surreal}: {error:?}", backend.name);
            backend.execute("DELETE FROM nodes", "DELETE nodes").await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_second_session_under_a_name_wins_and_a_late_write_of_the_first_changes_nothing() {
    on_two_stores(|first, second| async move {
        let store = first.as_ref();
        // Nobody joined yet.
        assert!(!first.put_node(&helper("gpu-1", "s1")).await.unwrap());
        assert_eq!(first.nodes().await.unwrap(), []);

        first.join_node(&helper("gpu-1", "s1")).await.unwrap();
        assert!(
            first
                .put_node(&with_room(helper("gpu-1", "s1"), 1))
                .await
                .unwrap()
        );
        second.join_node(&helper("gpu-1", "s2")).await.unwrap();
        assert!(
            !first
                .put_node(&with_room(helper("gpu-1", "s1"), 1))
                .await
                .unwrap()
        );
        assert!(!first.stop_node("gpu-1", "s1").await.unwrap());
        let seen = only(store).await;
        assert_eq!(seen.node, helper("gpu-1", "s2"));
        assert!(!seen.stopped);

        assert!(
            second
                .put_node(&with_room(helper("gpu-1", "s2"), 2))
                .await
                .unwrap()
        );
        assert_eq!(only(store).await.node, with_room(helper("gpu-1", "s2"), 2));
    })
    .await;
}

#[tokio::test]
async fn a_session_that_joins_while_the_first_writes_stays() {
    on_two_stores(|first, second| async move {
        for round in 0..20 {
            let (old, new) = (format!("old-{round}"), format!("new-{round}"));
            first.join_node(&helper("gpu-1", &old)).await.unwrap();
            let late = with_room(helper("gpu-1", &old), 1);
            let joining = helper("gpu-1", &new);
            let (put, stopped, joined) = tokio::join!(
                first.put_node(&late),
                first.stop_node("gpu-1", &old),
                second.join_node(&joining),
            );
            put.unwrap();
            stopped.unwrap();
            joined.unwrap();
            let seen = only(first.as_ref()).await;
            assert_eq!((seen.node, seen.stopped), (joining, false), "{round}");
        }
    })
    .await;
}

#[tokio::test]
async fn of_two_sessions_that_join_together_one_stays_whole() {
    on_two_stores(|first, second| async move {
        for round in 0..20 {
            let one = with_room(helper("gpu-1", &format!("a{round}")), 1);
            let two = with_room(helper("gpu-1", &format!("b{round}")), 2);
            let (a, b) = tokio::join!(first.join_node(&one), second.join_node(&two));
            a.unwrap();
            b.unwrap();
            let seen = only(first.as_ref()).await.node;
            assert!(seen == one || seen == two, "{seen:?}");
            let wrote = [
                first.put_node(&one).await.unwrap(),
                second.put_node(&two).await.unwrap(),
            ];
            assert_eq!(wrote, [seen == one, seen == two], "{round}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_stopped_machine_keeps_its_row_without_room_until_it_starts_or_joins_again() {
    on_every_backend(|backend| async move {
        let store = backend.store.as_ref();
        for (node, again) in [
            (main_node("a", "p1"), main_node("a", "p2")),
            (helper("a", "s1"), helper("a", "s1")),
        ] {
            let node = with_room(node, 1);
            if node.kind == NodeKind::Main {
                assert!(store.put_node(&node).await.unwrap());
            } else {
                store.join_node(&node).await.unwrap();
            }
            seen_ago(&backend, "a", 2 * MINUTE).await;
            assert!(!store.stop_node("a", "other").await.unwrap());
            assert!(!store.stop_node("other", &node.process).await.unwrap());
            assert!(!only(store).await.stopped);

            assert!(store.stop_node("a", &node.process).await.unwrap());
            // Its last timed write comes after the stop.
            assert!(!store.put_node(&node).await.unwrap(), "{}", backend.name);
            let seen = only(store).await;
            assert!(seen.stopped, "{}", backend.name);
            assert!(seen.unseen_for < MINUTE, "{seen:?}");
            assert_eq!(seen.node, Node { room: None, ..node });

            if again.kind == NodeKind::Main {
                assert!(store.put_node(&again).await.unwrap());
            } else {
                store.join_node(&again).await.unwrap();
            }
            let seen = only(store).await;
            assert_eq!((seen.node, seen.stopped), (again, false));
        }
    })
    .await;
}

#[tokio::test]
async fn a_main_takes_its_name_over_from_another_process_and_from_a_helper() {
    on_every_backend(|backend| async move {
        let store = backend.store.as_ref();
        store.join_node(&helper("a", "s1")).await.unwrap();
        for process in ["p1", "p2"] {
            let main = main_node("a", process);
            assert!(store.put_node(&main).await.unwrap(), "{}", backend.name);
            assert_eq!(only(store).await.node, main, "{}", backend.name);
        }
        assert!(!store.put_node(&helper("a", "p2")).await.unwrap());
        // The first process stops late.
        assert!(!store.stop_node("a", "p1").await.unwrap());
        assert!(!only(store).await.stopped, "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_machine_is_gone_after_five_minutes_by_the_databases_clock() {
    on_every_backend(|backend| async move {
        let store = backend.store.as_ref();
        let node = main_node("a", "p1");
        for stopped in [false, true] {
            store.put_node(&node).await.unwrap();
            if stopped {
                store.stop_node("a", "p1").await.unwrap();
            }
            for (minutes, gone) in [(4, false), (6, true)] {
                seen_ago(&backend, "a", minutes * MINUTE).await;
                let seen = only(store).await;
                assert_eq!(seen.is_gone(), gone, "{} {minutes}", backend.name);
                let expected = minutes * MINUTE;
                assert!(
                    seen.unseen_for >= expected && seen.unseen_for < expected + MINUTE,
                    "{seen:?}"
                );
            }
        }
        store.put_node(&main_node("a", "p2")).await.unwrap();
        assert!(!only(store).await.is_gone(), "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn a_node_not_seen_for_a_day_is_removed() {
    on_every_backend(|backend| async move {
        let store = backend.store.as_ref();
        for name in ["day", "hours", "now", "stopped"] {
            store.put_node(&main_node(name, "p1")).await.unwrap();
        }
        store.join_node(&helper("gpu-1", "s1")).await.unwrap();
        store.stop_node("stopped", "p1").await.unwrap();
        seen_ago(&backend, "hours", 23 * 60 * MINUTE).await;
        for name in ["day", "stopped", "gpu-1"] {
            seen_ago(&backend, name, 24 * 60 * MINUTE + MINUTE).await;
        }
        assert_eq!(store.remove_old_nodes().await.unwrap(), 3);
        let left = store.nodes().await.unwrap();
        let left: Vec<&str> = left.iter().map(|seen| seen.node.name.as_str()).collect();
        assert_eq!(left, ["hours", "now"], "{}", backend.name);
        assert_eq!(store.remove_old_nodes().await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn an_address_that_can_carry_a_secret_and_a_main_that_joins_are_refused() {
    on_every_backend(|backend| async move {
        let store = backend.store.as_ref();
        let refused = |error: StorageError| {
            assert!(matches!(error, StorageError::Invalid(_)), "{error}");
            assert!(!error.to_string().contains("hunter2"), "{error}");
        };
        for address in [
            "https://main-a.example:1",
            "main-a.example:1?key=hunter2",
            "u:hunter2@main-a.example:1",
            "main-a.example:1#hunter2",
            "main-a.example:1/hunter2",
            "hunter2",
            "main-a.example",
            "",
        ] {
            let address = Some(address.to_string());
            let main = Node {
                address: address.clone(),
                ..main_node("a", "p1")
            };
            refused(store.put_node(&main).await.unwrap_err());
            let helper = Node {
                address,
                ..helper("a", "s1")
            };
            refused(store.join_node(&helper).await.unwrap_err());
        }
        refused(store.join_node(&main_node("a", "p1")).await.unwrap_err());
        assert_eq!(store.nodes().await.unwrap(), [], "{}", backend.name);
    })
    .await;
}

#[tokio::test]
async fn an_open_store_notices_that_a_newer_apollo_updated_its_database() {
    on_every_backend(|backend| async move {
        let store = &backend.store;
        store.check_form().await.unwrap();
        let newer = "UPDATE database_form SET form = 3";
        backend.execute(newer, newer).await;
        let error = store.check_form().await.unwrap_err();
        assert!(
            matches!(error, StorageError::DatabaseTooNew { form: 3, known: 2 }),
            "{}: {error}",
            backend.name
        );
    })
    .await;
}
