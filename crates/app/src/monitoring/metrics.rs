//! The Prometheus listener (`[metrics]`): `GET /metrics` over plaintext HTTP
//! on a port of its own.

use std::sync::Arc;

use anyhow::{Context, anyhow};
use apollo_config::MetricsConfig;
use apollo_engine::lifecycle::Engine;
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::monitoring::allow::{Bound, Guard, Guarded, Published};

/// Serve `GET /metrics` when `[metrics]` is enabled, to the peers the list
/// in `rules` admits. The listener runs until the process exits. Returns its
/// socket.
pub(crate) async fn start(
    config: &MetricsConfig, engine: Engine, rules: watch::Receiver<Published>,
) -> anyhow::Result<Option<Bound>> {
    if !config.enabled {
        return Ok(None);
    }
    let addr = tokio::net::lookup_host((config.endpoint.as_str(), config.port))
        .await
        .with_context(|| format!("resolving [metrics] {}:{}", config.endpoint, config.port))?
        .next()
        .ok_or_else(|| {
            anyhow!(
                "no address for [metrics] {}:{}",
                config.endpoint,
                config.port
            )
        })?;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding the metrics listener on {addr}"))?;
    let bound = Bound::of(&listener).context("reading the metrics listener's socket")?;
    let list = rules.borrow().metrics.clone();
    match &list {
        Some(list) => {
            for warning in bound.check("metrics.allow", list)? {
                tracing::warn!("{warning}");
            }
        }
        None if !addr.ip().is_loopback() => tracing::warn!(
            %addr,
            "serving unauthenticated metrics on a non-loopback address to anyone who can \
             reach it; set [metrics].allow to choose who may scrape"
        ),
        None => {}
    }
    let counter = engine.clone();
    let guard = Guard::new(
        "metrics",
        "[metrics].allow",
        bound.local,
        Published::metrics_rules(rules),
        Arc::new(move |listener| counter.note_refused(listener)),
    );
    let app = axum::Router::new()
        .route("/metrics", axum::routing::get(answer))
        .with_state(engine);
    tracing::info!(%addr, "serving Prometheus metrics on /metrics");
    tracing::info!("{}", bound.describe("metrics", list.as_deref()));
    tokio::spawn(async move {
        if let Err(e) = Guarded::new(listener, guard).serve(app).await {
            tracing::error!(error = %e, "metrics listener stopped");
        }
    });
    Ok(Some(bound))
}

async fn answer(
    axum::extract::State(engine): axum::extract::State<Engine>,
) -> impl axum::response::IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        engine.metrics_text().await,
    )
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::{Duration, Instant, SystemTime};

    use apollo_config::Config;
    use apollo_domain::testing::DocsPage;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::ext::{ConfigExt, DatabaseConfigExt};
    use crate::status::dto::Webhook;
    use crate::status::{ServerInfo, StatusReport};
    use crate::testing::assert_in;

    #[tokio::test]
    async fn metrics_and_status_answer_while_the_database_hangs() {
        let dir = tempfile::tempdir().unwrap();
        let toml = format!(
            "[app]\ncache_dir = \"{}\"\n[database]\ntimeout = 1\n[database.sqlite]\npath = \"{}\"\n\
             [metrics]\nenabled = true\nport = 0\n\
             [webhook]\nurl = \"http://127.0.0.1:1\"\n",
            dir.path().display(),
            dir.path().join("apollo.db").display()
        );
        let config = toml.parse::<Config>().unwrap();
        let storage = apollo_storage::store::open(&config.database).await.unwrap();
        let (stalled, gate) = apollo_engine::testing::stalled::Stalled::new(storage);
        let sink = config.webhook_sink().unwrap();
        let engine = apollo_engine::testing::offline_engine::offline_engine(
            Arc::new(config.clone()),
            Arc::new(stalled),
            sink,
        )
        .unwrap();
        assert_in(&engine, &dir);
        let (_tx, rx) = watch::channel(Published {
            generation: 1,
            metrics: None,
        });
        let metrics = start(&config.metrics, engine.clone(), rx)
            .await
            .unwrap()
            .unwrap();
        let info = ServerInfo {
            started_at: SystemTime::now(),
            listen: "127.0.0.1:0".into(),
            tls: false,
            mutual_tls: false,
            auth: false,
            config_file: None,
            database: config.database.describe(),
            log_file: None,
        };
        let scrape = || async move {
            let mut stream = tokio::net::TcpStream::connect(metrics.local).await.unwrap();
            stream
                .write_all(b"GET /metrics HTTP/1.1\r\nhost: test\r\nconnection: close\r\n\r\n")
                .await
                .unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            answer
        };

        gate.shut();
        let at = Instant::now();
        let (answer, report) = tokio::join!(scrape(), StatusReport::from_engine(&engine, &info));
        // They wait [database].timeout, 1 s here.
        assert!(at.elapsed() < Duration::from_secs(2), "{:?}", at.elapsed());
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
        assert!(
            answer.contains("\napollo_metrics_database_ok 0\n"),
            "{answer}"
        );
        let empty = "\napollo_place_waiting{place=\"any\",class=\"bulk\"} 0\n";
        assert!(answer.contains(empty), "{answer}");
        assert_eq!(report.places.len(), 2);
        assert_eq!(report.tasks, None);
        assert_eq!(
            report.webhook,
            Some(Webhook {
                url: "http://127.0.0.1:1".into(),
                pending: None
            })
        );
        let text = report.render(SystemTime::now(), None);
        assert!(
            text.contains("\ntasks      database unavailable\n"),
            "{text}"
        );

        gate.open();
        let (answer, report) = tokio::join!(scrape(), StatusReport::from_engine(&engine, &info));
        assert!(
            answer.contains("\napollo_metrics_database_ok 1\n"),
            "{answer}"
        );
        assert!(report.tasks.is_some());
        assert_eq!(report.webhook.unwrap().pending, Some(0));
    }

    /// The metric families of `scrape` that no row of the page's tables names.
    fn undocumented(scrape: &str, page: &DocsPage) -> Vec<String> {
        // A row may name several, as in "`a` / `b`".
        let rows = page
            .text
            .lines()
            .filter(|line| line.starts_with("| `apollo_"));
        let shown: Vec<&str> = rows
            .filter_map(|row| row.split('|').nth(1))
            .flat_map(|cell| cell.split('`').skip(1).step_by(2))
            .collect();
        scrape
            .lines()
            .filter_map(|line| line.strip_prefix("# TYPE ")?.split(' ').next())
            .filter(|family| !shown.contains(family))
            .map(String::from)
            .collect()
    }

    #[tokio::test]
    async fn the_operations_page_has_a_row_for_every_metric() {
        let dir = tempfile::tempdir().unwrap();
        let toml = format!(
            "[app]\ncache_dir = \"{}\"\n[database.sqlite]\npath = \"{}\"\n\
             [webhook]\nurl = \"http://127.0.0.1:1\"\n",
            dir.path().display(),
            dir.path().join("apollo.db").display()
        );
        let config = toml.parse::<Config>().unwrap();
        let storage = apollo_storage::store::open(&config.database).await.unwrap();
        let sink = config.webhook_sink().unwrap();
        let engine =
            apollo_engine::testing::offline_engine::offline_engine(Arc::new(config), storage, sink)
                .unwrap();
        assert_in(&engine, &dir);
        let scrape = engine.metrics_text().await;
        for judges in ["apollo_judge_state", "apollo_bulk_in_flight"] {
            assert!(scrape.contains(&format!("# TYPE {judges} ")), "{scrape}");
        }

        let page = DocsPage::read("operations.md");
        let missing = undocumented(&scrape, &page);
        assert!(missing.is_empty(), "not on the page: {missing:?}");

        let without = DocsPage {
            text: page.text.replace("| `apollo_judge_queued` |", "| |"),
            ..page
        };
        assert_eq!(undocumented(&scrape, &without), ["apollo_judge_queued"]);
    }
}
