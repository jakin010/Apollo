use apollo_engine::Lifecycle;
use tokio::net::TcpStream;

use super::setup::{config_in, model_in, reloader_in};
use crate::testing::{ask, health_config};

#[tokio::test]
async fn a_reload_publishes_metrics_allow_once_it_applies() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("apollo.toml");
    let model = model_in(&dir);
    let toml = |port: u16, allow: &str| {
        let metrics = format!("[metrics]\nenabled = true\nport = {port}\n{allow}{model}");
        config_in(&dir, "port = 1\n", &metrics)
    };
    // Loopback may scrape. Port 0: one of its own.
    let reloader = reloader_in(&dir, &toml(0, "allow = [\"127.0.0.1\"]\n"), None).await;
    let addr = reloader.metrics.unwrap().local;
    let first = reloader.published.borrow().generation;
    let mut open = TcpStream::connect(addr).await.unwrap();
    assert_eq!(ask(&mut open, "GET", "/metrics").await.0, 200);

    // A list that can't match on loopback fails the reload, and the
    // running one stays.
    std::fs::write(&file, toml(addr.port(), "allow = [\"10.0.0.0/8\"]\n")).unwrap();
    let err = reloader.reload().await.unwrap_err().to_string();
    assert!(
        err.starts_with("metrics.allow: no entry can match on 127.0.0.1:"),
        "{err}"
    );
    assert_eq!(reloader.published.borrow().generation, first);
    assert_eq!(reloader.engine.config_generation().0, first);
    assert_eq!(ask(&mut open, "GET", "/metrics").await.0, 200);

    // One that can match there but leaves this peer out applies, with
    // the reload's generation: the open connection's next request is
    // refused.
    std::fs::write(&file, toml(addr.port(), "allow = [\"127.0.0.2\"]\n")).unwrap();
    let outcome = reloader.reload().await.unwrap();
    assert!(outcome.generation > first);
    assert_eq!(reloader.published.borrow().generation, outcome.generation);
    let (status, head, _) = ask(&mut open, "GET", "/metrics").await;
    assert_eq!(status, 403);
    assert!(head.contains("\r\nconnection: close\r\n"), "{head}");
}

#[tokio::test]
async fn a_reload_warns_of_a_health_allow_the_next_start_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("apollo.toml");
    let model = model_in(&dir);
    let lc = Lifecycle::new();
    let health = crate::monitoring::health::start(&health_config(""), &lc)
        .await
        .unwrap()
        .unwrap();
    let port = health.local.port();
    let toml = |endpoint: &str, allow: &str| {
        let health = format!(
            "[health]\nenabled = true\nendpoint = \"{endpoint}\"\nport = {port}\n{allow}{model}"
        );
        config_in(&dir, "port = 1\n", &health)
    };
    let reloader = reloader_in(&dir, &toml("127.0.0.1", ""), Some(health)).await;

    // On the same address, a list that can't match there: the reload
    // goes through, and says the next start will fail.
    std::fs::write(&file, toml("127.0.0.1", "allow = [\"10.20.0.0/16\"]\n")).unwrap();
    let outcome = reloader.reload().await.unwrap();
    assert_eq!(outcome.restart_required, ["health.allow"]);
    let fails =
        format!("the next start will fail: health.allow: no entry can match on 127.0.0.1:{port}: ");
    assert!(
        outcome.warnings.len() == 1 && outcome.warnings[0].starts_with(&fails),
        "{:?}",
        outcome.warnings
    );
    // One that can match: nothing to say.
    std::fs::write(&file, toml("127.0.0.1", "allow = [\"127.0.0.1\"]\n")).unwrap();
    assert_eq!(
        reloader.reload().await.unwrap().warnings,
        Vec::<String>::new()
    );
    // On another address, the next start checks it there.
    std::fs::write(&file, toml("0.0.0.0", "allow = [\"10.20.0.0/16\"]\n")).unwrap();
    let outcome = reloader.reload().await.unwrap();
    assert_eq!(
        outcome.restart_required,
        ["health.endpoint", "health.allow"]
    );
    assert_eq!(outcome.warnings, Vec::<String>::new());
}
