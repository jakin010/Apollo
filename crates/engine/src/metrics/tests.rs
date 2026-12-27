use super::writer::number;
use super::{CounterVec, Histogram, Writer};

#[test]
fn histograms_render_cumulative_buckets() {
    let h = Histogram::new(&[1.0, 2.0]);
    for v in [0.5, 1.5, 1.7, 9.0] {
        h.observe(v);
    }
    let mut w = Writer::default();
    w.histogram("x_seconds", "X.", &[("m\"1", &h)]);
    let text = w.0;
    assert!(text.contains("# TYPE x_seconds histogram"), "{text}");
    assert!(
        text.contains("x_seconds_bucket{model=\"m\\\"1\",le=\"1\"} 1"),
        "{text}"
    );
    assert!(
        text.contains("x_seconds_bucket{model=\"m\\\"1\",le=\"2\"} 3"),
        "{text}"
    );
    assert!(
        text.contains("x_seconds_bucket{model=\"m\\\"1\",le=\"+Inf\"} 4"),
        "{text}"
    );
    assert!(
        text.contains("x_seconds_sum{model=\"m\\\"1\"} 12.7"),
        "{text}"
    );
    assert!(
        text.contains("x_seconds_count{model=\"m\\\"1\"} 4"),
        "{text}"
    );
}

#[test]
fn numbers_and_counters() {
    assert_eq!(number(3.0), "3");
    assert_eq!(number(0.25), "0.25");
    assert_eq!(number(f64::INFINITY), "+Inf");
    let c = CounterVec::default();
    c.inc(&["finished", "ok"]);
    c.inc(&["finished", "ok"]);
    c.inc(&["progress", "error"]);
    let mut w = Writer::default();
    w.counter_vec("d_total", "D.", &["event", "result"], &c);
    assert!(
        w.0.contains("d_total{event=\"finished\",result=\"ok\"} 2"),
        "{}",
        w.0
    );
    assert!(
        w.0.contains("d_total{event=\"progress\",result=\"error\"} 1"),
        "{}",
        w.0
    );
}

mod engine_metrics {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use apollo_domain::model::DeviceSpec;
    use apollo_domain::task::WorkClass;
    use apollo_inference::PdqHashIndex;
    use apollo_storage::store::Storage;

    use crate::Lifecycle;
    use crate::admission::Admission;
    use crate::blocklist::Blocklists;
    use crate::dto::budget_status::BudgetStatus;
    use crate::dto::engine_status::EngineStatus;
    use crate::dto::model_status::ModelStatus;
    use crate::dto::{JudgeStatus, PlaceStatus};
    use crate::error::Overload;
    use crate::judge::JudgeState;
    use crate::metrics::EngineMetrics;
    use crate::status::StatusReader;
    use crate::testing::config::JUDGED;
    use crate::testing::live::TinyLive;
    use crate::testing::stalled::Stalled;
    use crate::testing::store::Scratch;

    /// `vit` with a `max_pending`, and `hash` matching against the
    /// database list `known`.
    const MODELS: &str = r#"
        [models.vit]
        architecture = "vit"
        path = "{models}/vit"
        id2label = { 0 = "normal", 1 = "nsfw" }
        max_pending = 4

        [models.hash]
        architecture = "pdq"
        hash_source = "database"
        list = "known"
        categories = { 1 = "x" }

        [[plans.classify.stages]]
        steps = [{ model = "vit" }]
    "#;

    const LIMIT: Duration = Duration::from_secs(5);

    fn model(label: &str, device: Option<DeviceSpec>, admitted: usize) -> ModelStatus {
        ModelStatus {
            label: label.to_string(),
            repo: String::new(),
            path: None,
            architecture: "vit".to_string(),
            enabled: true,
            device,
            loaded: true,
            keep_in_memory: false,
            batch: 1,
            input_size: None,
            queued_jobs: 2,
            admitted,
            loads: 1,
            classified: 0,
            last_used: None,
        }
    }

    /// `vit` on metal:1 with one task admitted, `hash` on the CPU, and a
    /// unified budget without a Metal limit.
    fn sample_status() -> EngineStatus {
        EngineStatus {
            device: DeviceSpec::Auto,
            in_flight: 3,
            waiting: 2,
            max_pending: 10,
            bulk_in_flight: 4,
            bulk_waiting: 5,
            max_pending_bulk: 20,
            places: PlaceStatus::all(&[]),
            memory_bytes: Some(2048),
            max_memory_bytes: Some(4096),
            models: vec![
                model("vit", Some(DeviceSpec::Metal(1)), 1),
                model("hash", Some(DeviceSpec::Cpu), 0),
            ],
            budgets: vec![BudgetStatus {
                name: "unified".to_string(),
                limit_bytes: Some(4096),
                footprint_bytes: Some(2048),
                metal_bytes: Some(512),
                metal_limit_bytes: None,
                models: vec!["vit".to_string(), "hash".to_string()],
            }],
            blocklists: Vec::new(),
            judges: Vec::new(),
            disabled_plans: BTreeMap::new(),
            restart_required: Vec::new(),
            stored: None,
        }
    }

    async fn text(
        metrics: &EngineMetrics, tiny: &TinyLive, store: &dyn Storage, blocklists: &Blocklists,
    ) -> String {
        metrics
            .text_within(&tiny.live, &sample_status(), store, blocklists, LIMIT)
            .await
    }

    #[tokio::test]
    async fn the_text_keeps_today_s_names_and_labels_and_shows_each_model_s_device() {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let tiny = TinyLive::new(MODELS);
            let metrics = EngineMetrics::new(Lifecycle::new());
            metrics.counters().model("vit");
            let text = text(&metrics, &tiny, &*scratch.store(), &Blocklists::default()).await;

            let families = [
                "apollo_build_info",
                "apollo_config_generation",
                "apollo_config_loaded_timestamp_seconds",
                "apollo_ready",
                "apollo_lifecycle_phase",
                "apollo_drained",
                "apollo_ready_strict",
                "apollo_utilization",
                "apollo_lb_weight",
                "apollo_degraded",
                "apollo_submissions_total",
                "apollo_submissions_overloaded_total",
                "apollo_metrics_database_ok",
                "apollo_tasks",
                "apollo_items_in_flight",
                "apollo_max_pending",
                "apollo_bulk_in_flight",
                "apollo_max_pending_bulk",
                "apollo_memory_bytes",
                "apollo_memory_limit_bytes",
                "apollo_place_waiting",
                "apollo_place_oldest_waiting_seconds",
                "apollo_tasks_expired_total",
                "apollo_fetch_bytes_total",
                "apollo_fetch_seconds",
                "apollo_fetch_failures_total",
                "apollo_cache_hits_total",
                "apollo_webhook_deliveries_total",
                "apollo_listener_refused_total",
                "apollo_model_device",
                "apollo_model_loaded",
                "apollo_model_queued_jobs",
                "apollo_model_items_admitted",
                "apollo_model_utilization",
                "apollo_model_inferences_total",
                "apollo_model_failures_total",
                "apollo_model_loads_total",
                "apollo_scans_total",
                "apollo_scan_frames_total",
                "apollo_scan_early_exits_total",
                "apollo_model_batch_size",
                "apollo_model_batch_seconds",
                "apollo_model_load_seconds",
                "apollo_judge_state",
                "apollo_judge_queued",
                "apollo_judge_running",
                "apollo_judge_deadline_misses_total",
                "apollo_judgements_total",
                "apollo_memory_budget_limit_bytes",
                "apollo_memory_budget_footprint_bytes",
                "apollo_memory_budget_metal_bytes",
                "apollo_memory_budget_metal_limit_bytes",
                "apollo_blocklist_applied_version",
                "apollo_blocklist_entries",
                "apollo_blocklist_sync_failures_total",
                "apollo_blocklist_unknown_category_total",
            ];
            let shown: Vec<&str> = text
                .lines()
                .filter_map(|line| line.strip_prefix("# TYPE ")?.split(' ').next())
                .collect();
            assert_eq!(shown, families);
            for gone in [
                "apollo_items_finished_total",
                "apollo_slots",
                "\napollo_webhooks_pending ",
                "apollo_blocklist_applied_version{",
            ] {
                assert!(!text.contains(gone), "{gone} in {text}");
            }
            for sample in [
                "apollo_config_generation 1\n",
                "apollo_lifecycle_phase{phase=\"starting\"} 1\n",
                "apollo_lifecycle_phase{phase=\"serving\"} 0\n",
                "apollo_degraded{reason=\"load\"} 0\n",
                "apollo_metrics_database_ok 1\n",
                "apollo_tasks{state=\"queued\"} 0\n",
                "apollo_tasks{state=\"deleted\"} 0\n",
                "apollo_items_in_flight 3\n",
                "apollo_max_pending 10\n",
                "apollo_bulk_in_flight 4\n",
                "apollo_max_pending_bulk 20\n",
                "apollo_memory_bytes 2048\n",
                "apollo_memory_limit_bytes 4096\n",
                "apollo_place_waiting{place=\"any\",class=\"interactive\"} 0\n",
                "apollo_place_waiting{place=\"any\",class=\"bulk\"} 0\n",
                "apollo_place_waiting{place=\"main\",class=\"interactive\"} 0\n",
                "apollo_place_waiting{place=\"main\",class=\"bulk\"} 0\n",
                "apollo_place_oldest_waiting_seconds{place=\"any\"} 0\n",
                "apollo_place_oldest_waiting_seconds{place=\"main\"} 0\n",
                "apollo_tasks_expired_total{place=\"any\"} 0\n",
                "apollo_tasks_expired_total{place=\"main\"} 0\n",
                "apollo_model_device{model=\"vit\",device=\"metal:1\"} 1\n",
                "apollo_model_device{model=\"hash\",device=\"cpu\"} 1\n",
                "apollo_model_loaded{model=\"vit\"} 1\n",
                "apollo_model_queued_jobs{model=\"hash\"} 2\n",
                "apollo_model_items_admitted{model=\"vit\"} 1\n",
                "apollo_model_utilization{model=\"vit\"} 0.25\n",
                "apollo_model_inferences_total{model=\"vit\"} 0\n",
                "apollo_model_batch_size_count{model=\"vit\"} 0\n",
                "apollo_memory_budget_limit_bytes{budget=\"unified\"} 4096\n",
                "apollo_memory_budget_metal_bytes{budget=\"unified\"} 512\n",
                "apollo_blocklist_entries{list=\"known\"} 0\n",
                "apollo_blocklist_sync_failures_total{list=\"known\"} 0\n",
            ] {
                assert!(text.contains(sample), "{sample:?} in {text}");
            }
            // Only models with a max_pending have a utilization, and a budget
            // only the figures it has.
            assert!(
                !text.contains("apollo_model_utilization{model=\"hash\"}"),
                "{text}"
            );
            assert!(
                !text.contains("apollo_memory_budget_metal_limit_bytes{"),
                "{text}"
            );
        })
        .await;
    }

    /// The lines of the judge and bulk families in `text`, `# HELP` left out.
    fn judge_and_bulk_lines(text: &str) -> Vec<&str> {
        text.lines()
            .filter(|line| !line.starts_with("# HELP"))
            .filter(|line| {
                let name = line.strip_prefix("# TYPE ").unwrap_or(line);
                ["apollo_judge", "apollo_bulk_", "apollo_max_pending_bulk"]
                    .iter()
                    .any(|family| name.starts_with(family))
            })
            .collect()
    }

    #[tokio::test]
    async fn each_judge_shows_its_state_tasks_and_outcomes_and_never_a_reason() {
        let scratch = Scratch::sqlite().await;
        let tiny = TinyLive::new(MODELS);
        let metrics = EngineMetrics::new(Lifecycle::new());
        let mut status = sample_status();
        status.judges = vec![
            JudgeStatus {
                name: "pro\"files".into(),
                state: JudgeState::Ready,
                policy_revision: Some("3f9a0c12".into()),
                warnings: vec!["likely wrong".into()],
                queued: 6,
                unfinished: 11,
                max_queued: 64,
                running: 2,
                done: 9,
                failed: 5,
                cancelled: 3,
                deadline_misses: 4,
            },
            JudgeStatus {
                name: "second".into(),
                state: JudgeState::Unavailable("no list `known`".into()),
                policy_revision: None,
                warnings: Vec::new(),
                queued: 0,
                unfinished: 0,
                max_queued: 64,
                running: 0,
                done: 0,
                failed: 0,
                cancelled: 0,
                deadline_misses: 0,
            },
        ];
        let blocklists = Blocklists::default();
        let text = metrics
            .text_within(&tiny.live, &status, &*scratch.store(), &blocklists, LIMIT)
            .await;
        assert_eq!(
            judge_and_bulk_lines(&text),
            [
                "# TYPE apollo_bulk_in_flight gauge",
                "apollo_bulk_in_flight 4",
                "# TYPE apollo_max_pending_bulk gauge",
                "apollo_max_pending_bulk 20",
                "# TYPE apollo_judge_state gauge",
                r#"apollo_judge_state{judge="pro\"files",state="ready"} 1"#,
                r#"apollo_judge_state{judge="pro\"files",state="loading"} 0"#,
                r#"apollo_judge_state{judge="pro\"files",state="unavailable"} 0"#,
                r#"apollo_judge_state{judge="second",state="ready"} 0"#,
                r#"apollo_judge_state{judge="second",state="loading"} 0"#,
                r#"apollo_judge_state{judge="second",state="unavailable"} 1"#,
                "# TYPE apollo_judge_queued gauge",
                r#"apollo_judge_queued{judge="pro\"files"} 6"#,
                r#"apollo_judge_queued{judge="second"} 0"#,
                "# TYPE apollo_judge_running gauge",
                r#"apollo_judge_running{judge="pro\"files"} 2"#,
                r#"apollo_judge_running{judge="second"} 0"#,
                "# TYPE apollo_judge_deadline_misses_total counter",
                r#"apollo_judge_deadline_misses_total{judge="pro\"files"} 4"#,
                r#"apollo_judge_deadline_misses_total{judge="second"} 0"#,
                "# TYPE apollo_judgements_total counter",
                r#"apollo_judgements_total{judge="pro\"files",outcome="done"} 9"#,
                r#"apollo_judgements_total{judge="pro\"files",outcome="failed"} 5"#,
                r#"apollo_judgements_total{judge="pro\"files",outcome="cancelled"} 3"#,
                r#"apollo_judgements_total{judge="second",outcome="done"} 0"#,
                r#"apollo_judgements_total{judge="second",outcome="failed"} 0"#,
                r#"apollo_judgements_total{judge="second",outcome="cancelled"} 0"#,
            ]
        );
        for left_out in ["no list", "likely wrong", "3f9a0c12"] {
            assert!(!text.contains(left_out), "{left_out} in {text}");
        }
    }

    #[tokio::test]
    async fn a_judge_that_never_ran_shows_0_everywhere_and_no_judge_has_no_sample() {
        let scratch = Scratch::sqlite().await;
        let metrics = EngineMetrics::new(Lifecycle::new());
        let blocklists = Blocklists::default();
        for (toml, lines) in [
            (
                JUDGED,
                vec![
                    r#"apollo_judge_state{judge="profiles",state="ready"} 0"#,
                    r#"apollo_judge_state{judge="profiles",state="loading"} 0"#,
                    // Without a secret watch no judge is ready.
                    r#"apollo_judge_state{judge="profiles",state="unavailable"} 1"#,
                    r#"apollo_judge_queued{judge="profiles"} 0"#,
                    r#"apollo_judge_running{judge="profiles"} 0"#,
                    r#"apollo_judge_deadline_misses_total{judge="profiles"} 0"#,
                    r#"apollo_judgements_total{judge="profiles",outcome="done"} 0"#,
                    r#"apollo_judgements_total{judge="profiles",outcome="failed"} 0"#,
                    r#"apollo_judgements_total{judge="profiles",outcome="cancelled"} 0"#,
                ],
            ),
            (MODELS, Vec::new()),
        ] {
            let tiny = TinyLive::new(toml);
            let admission = Admission::default();
            let reader = StatusReader::new(
                &tiny.live,
                admission.taken(),
                &blocklists,
                metrics.counters(),
            );
            let status = reader.read();
            let text = metrics
                .text_within(&tiny.live, &status, &*scratch.store(), &blocklists, LIMIT)
                .await;
            let samples: Vec<&str> = judge_and_bulk_lines(&text)
                .into_iter()
                .filter(|line| line.starts_with("apollo_judge"))
                .collect();
            assert_eq!(samples, lines);
        }
    }

    #[tokio::test]
    async fn a_model_without_an_open_device_has_no_device_sample() {
        let scratch = Scratch::sqlite().await;
        let tiny = TinyLive::new(MODELS);
        let metrics = EngineMetrics::new(Lifecycle::new());
        let mut status = sample_status();
        status.models[0].device = None;
        let text = metrics
            .text_within(
                &tiny.live,
                &status,
                &*scratch.store(),
                &Blocklists::default(),
                LIMIT,
            )
            .await;
        assert!(
            !text.contains("apollo_model_device{model=\"vit\""),
            "{text}"
        );
        assert!(
            text.contains("apollo_model_device{model=\"hash\",device=\"cpu\"} 1\n"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn pending_webhook_events_show_only_with_a_webhook_target() {
        Scratch::on_every_backend(async |scratch: &Scratch| {
            let mut tiny = TinyLive::new(MODELS);
            tiny.live.webhook_target = Some("http://127.0.0.1:9/hook".to_string());
            let metrics = EngineMetrics::new(Lifecycle::new());
            let text = text(&metrics, &tiny, &*scratch.store(), &Blocklists::default()).await;
            assert!(text.contains("apollo_webhooks_pending 0\n"), "{text}");
        })
        .await;
    }

    #[tokio::test]
    async fn a_loaded_copy_shows_its_version_and_entries() {
        let scratch = Scratch::sqlite().await;
        let tiny = TinyLive::new(MODELS);
        let metrics = EngineMetrics::new(Lifecycle::new());
        let blocklists = Blocklists::default();
        assert!(
            blocklists
                .handle("known")
                .publish(PdqHashIndex::new(3, "e", Vec::new()))
        );
        let text = text(&metrics, &tiny, &*scratch.store(), &blocklists).await;
        assert!(
            text.contains("apollo_blocklist_applied_version{list=\"known\"} 3\n"),
            "{text}"
        );
        assert!(
            text.contains("apollo_blocklist_entries{list=\"known\"} 0\n"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn refusals_count_by_listener_from_zero() {
        let scratch = Scratch::sqlite().await;
        let tiny = TinyLive::new(MODELS);
        let metrics = EngineMetrics::new(Lifecycle::new());
        let before = text(&metrics, &tiny, &*scratch.store(), &Blocklists::default()).await;
        for listener in ["metrics", "health", "agent"] {
            let sample = format!("apollo_listener_refused_total{{listener=\"{listener}\"}} 0\n");
            assert!(before.contains(&sample), "{sample:?} in {before}");
        }
        metrics.note_refused("health");
        metrics.note_refused("health");
        let after = text(&metrics, &tiny, &*scratch.store(), &Blocklists::default()).await;
        assert!(
            after.contains("apollo_listener_refused_total{listener=\"health\"} 2\n"),
            "{after}"
        );
        assert!(
            after.contains("apollo_listener_refused_total{listener=\"agent\"} 0\n"),
            "{after}"
        );
    }

    #[tokio::test]
    async fn a_bulk_refusal_has_its_reason_and_bulk_work_is_not_in_flight() {
        let scratch = Scratch::sqlite().await;
        let mut tiny = TinyLive::new(MODELS);
        tiny.live.max_pending_bulk = 1;
        let metrics = EngineMetrics::new(Lifecycle::new());
        let blocklists = Blocklists::default();
        let admission = Admission::default();
        let vit = ["vit".to_string()];
        admission.enter("interactive", "claim", WorkClass::Interactive, None, &vit);
        admission.enter("bulk", "claim", WorkClass::Bulk, None, &vit);
        metrics.counters().overloaded(Overload::Bulk);

        let status = StatusReader::new(
            &tiny.live,
            admission.taken(),
            &blocklists,
            metrics.counters(),
        )
        .read();
        let text = metrics
            .text_within(&tiny.live, &status, &*scratch.store(), &blocklists, LIMIT)
            .await;
        for sample in [
            "apollo_submissions_overloaded_total{reason=\"bulk\"} 1\n",
            "apollo_items_in_flight 1\n",
            "apollo_bulk_in_flight 1\n",
            "apollo_max_pending_bulk 1\n",
            "apollo_model_items_admitted{model=\"vit\"} 1\n",
        ] {
            assert!(text.contains(sample), "{sample:?} in {text}");
        }
    }

    #[tokio::test]
    async fn a_database_that_does_not_answer_in_time_leaves_its_counts_out() {
        let scratch = Scratch::sqlite().await;
        let mut tiny = TinyLive::new(MODELS);
        tiny.live.webhook_target = Some("http://127.0.0.1:9/hook".to_string());
        let (stalled, gate) = Stalled::new(scratch.store());
        gate.shut();
        let metrics = EngineMetrics::new(Lifecycle::new());
        let text = tokio::time::timeout(
            LIMIT,
            metrics.text_within(
                &tiny.live,
                &sample_status(),
                &stalled,
                &Blocklists::default(),
                Duration::from_millis(50),
            ),
        )
        .await
        .expect("the text within its limit");
        assert!(text.contains("apollo_metrics_database_ok 0\n"), "{text}");
        assert!(!text.contains("apollo_tasks{"), "{text}");
        assert!(!text.contains("\napollo_webhooks_pending "), "{text}");
        assert!(text.contains("apollo_items_in_flight 3\n"), "{text}");
        assert!(
            text.contains("apollo_model_device{model=\"vit\",device=\"metal:1\"} 1\n"),
            "{text}"
        );
        gate.open();
    }
}
