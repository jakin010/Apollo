use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::testing::{Fixture, NSFW, PIPELINE, Recorder, config_in, image};
use crate::{Engine, Run, Submission};

#[tokio::test]
async fn metrics_render_in_the_prometheus_format() {
    let f = Fixture::with_config(PIPELINE).await;
    // A rejected submission is counted.
    let bad = Submission {
        input: image(),
        run: Run::Models(vec!["nope".into()]),
        metadata: Default::default(),
        request_id: None,
        content_hash: None,
    };
    assert!(f.engine.submit(bad, None).await.is_err());
    f.engine.note_refused("metrics");
    let text = f.engine.metrics_text().await;
    for line in [
        "# TYPE apollo_build_info gauge",
        "apollo_submissions_total{outcome=\"invalid\"} 1",
        "apollo_listener_refused_total{listener=\"metrics\"} 1",
        // Each listener's series is there before its first refusal.
        "apollo_listener_refused_total{listener=\"health\"} 0",
        "apollo_listener_refused_total{listener=\"agent\"} 0",
        "apollo_config_generation 1",
        "# TYPE apollo_ready gauge",
        "apollo_ready 1",
        "apollo_lifecycle_phase{phase=\"starting\"} 0",
        "apollo_lifecycle_phase{phase=\"serving\"} 1",
        "apollo_lifecycle_phase{phase=\"draining\"} 0",
        "apollo_drained 0",
        "apollo_ready_strict 1",
        "apollo_degraded{reason=\"load\"} 0",
        "apollo_degraded{reason=\"database\"} 0",
        "# TYPE apollo_model_utilization gauge",
        "apollo_model_loaded{model=\"nsfw\"} 0",
        "apollo_metrics_database_ok 1",
        "apollo_tasks{state=\"queued\"} 0",
        "# TYPE apollo_model_batch_seconds histogram",
        "apollo_fetch_seconds_bucket{le=\"+Inf\"} 0",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
    // Idle: only the memory in use (against the fixture's cap) counts, once
    // the sampler has read it, and the weight follows in steps of 5.
    let value = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or_else(|| panic!("no {name} in\n{text}"))
    };
    let (utilization, weight) = (value("apollo_utilization"), value("apollo_lb_weight"));
    assert!(utilization < 0.5, "{text}");
    assert_eq!(weight, 5.0 * (20.0 * (1.0 - utilization)).round(), "{text}");
    // SQLite: no shared database to be in touch with.
    assert!(!has_family(&text, "apollo_database_up"), "{text}");
    assert!(
        !has_family(&text, "apollo_database_last_contact_seconds"),
        "{text}"
    );
    // Every sample line is `name{labels} value` with a numeric value.
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let value = line.rsplit(' ').next().unwrap();
        assert!(
            value.parse::<f64>().is_ok() || value == "+Inf",
            "bad sample {line:?}"
        );
    }

    // Drained by hand: no longer ready, still serving.
    assert!(f.engine.lifecycle().set_drained(true));
    let text = f.engine.metrics_text().await;
    for line in [
        "apollo_drained 1",
        "apollo_ready 0",
        "apollo_ready_strict 0",
        "apollo_lb_weight 0",
        "apollo_lifecycle_phase{phase=\"serving\"} 1",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
    assert!(f.engine.lifecycle().set_drained(false));
    let text = f.engine.metrics_text().await;
    for line in ["apollo_drained 0", "apollo_ready 1"] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }

    // Draining: no longer ready.
    assert!(f.engine.lifecycle().drain());
    let text = f.engine.metrics_text().await;
    for line in [
        "apollo_ready 0",
        "apollo_ready_strict 0",
        "apollo_lb_weight 0",
        "apollo_lifecycle_phase{phase=\"serving\"} 0",
        "apollo_lifecycle_phase{phase=\"draining\"} 1",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
}

/// Whether `text` has a sample or the `# TYPE` line of family `name`.
fn has_family(text: &str, name: &str) -> bool {
    text.lines().any(|l| {
        l.strip_prefix(name)
            .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('{'))
            || l.starts_with(&format!("# TYPE {name} "))
    })
}

#[tokio::test]
async fn metrics_answer_while_the_database_hangs() {
    let dir = tempfile::tempdir().unwrap();
    let config = config_in(&dir, NSFW);
    let sqlite = apollo_storage::open(&config.database).await.unwrap();
    let (stalled, gate) = crate::testing::Stalled::new(sqlite);
    let sink = Arc::new(Recorder::default());
    let engine = Engine::new(Arc::new(config), Arc::new(stalled), Some(sink)).unwrap();

    gate.shut();
    let at = Instant::now();
    let text = engine.metrics_within(Duration::from_millis(300)).await;
    assert!(at.elapsed() < Duration::from_secs(1), "{:?}", at.elapsed());
    assert!(
        text.lines().any(|l| l == "apollo_metrics_database_ok 0"),
        "{text}"
    );
    for name in ["apollo_tasks", "apollo_webhooks_pending"] {
        assert!(!has_family(&text, name), "{name} in\n{text}");
    }
    // The rest needs no database.
    for line in ["apollo_ready 1", "apollo_model_loaded{model=\"nsfw\"} 0"] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
    assert_eq!(
        engine.status_within(Duration::from_millis(50)).await.stored,
        None
    );

    // Once it answers, so do the counts.
    gate.open();
    let text = engine.metrics_text().await;
    for line in [
        "apollo_metrics_database_ok 1",
        "apollo_tasks{state=\"queued\"} 0",
        "apollo_webhooks_pending 0",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "missing {line:?} in\n{text}"
        );
    }
}
