use std::time::{Duration, UNIX_EPOCH};

use super::sample::sample;
use crate::status::dto::{Blocklist, Judge, Load, Memory, Place};
use crate::status::render::{bytes, duration, thousands};
use crate::status::{Rates, StatusReport};

#[test]
fn formats_units() {
    assert_eq!(duration(5), "5s");
    assert_eq!(duration(185), "3m 5s");
    assert_eq!(duration(7_980), "2h 13m");
    assert_eq!(duration(2 * 86_400 + 3 * 3600), "2d 3h");
    assert_eq!(bytes(512), "512 B");
    assert_eq!(bytes(1536), "1.5 KiB");
    assert_eq!(bytes(3 * 1024 * 1024 * 1024 / 2), "1.5 GiB");
    assert_eq!(thousands(0), "0");
    assert_eq!(thousands(1204), "1,204");
    assert_eq!(thousands(1_234_567), "1,234,567");
}

#[test]
fn renders_a_readable_summary() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000_000 + 8_000);
    let text = sample().render(now, None);
    assert!(
        !text.contains("RATE") && !text.contains("throughput"),
        "{text}"
    );
    assert!(
        text.starts_with("apollo 1.0.0 — running (pid 4242), up 2h 13m"),
        "{text}"
    );
    assert!(text.contains("\n  phase      serving\n"), "{text}");
    assert!(text.contains("TLS on, auth on"), "{text}");
    assert!(
        text.contains("/etc/apollo/config.toml (generation 3, reloaded 2m 0s ago)"),
        "{text}"
    );
    assert!(text.contains("1.5 GiB used (limit 4.0 GiB)"), "{text}");
    let work = "
queue      3 interactive items running here, 1 waiting (limit 1,024); 2 of 20 slots busy with them, 1 waiting
bulk       1,200 items running here, 40 waiting (limit 5,000); 10 of 20 slots busy with them and judges, 50 waiting
";
    assert!(text.contains(work), "{work:?} in\n{text}");
    assert!(
        text.contains("\nload       42% utilization, weight 60\n"),
        "{text}"
    );
    assert!(
        text.contains("\n  database   sqlite /var/lib/apollo/apollo.db\n"),
        "{text}"
    );
    assert!(text.contains("1,204 completed"));
    assert!(text.contains("https://hooks.example.com — 0 pending deliveries"));
    assert!(text.contains("general"));
    assert!(text.contains("loaded (pinned)"));
    assert!(text.contains("12,402"));
    assert!(text.contains("3s ago"), "{text}");
}

#[test]
fn renders_database_unavailable_for_counts_it_could_not_read() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000_000 + 8_000);
    let mut report = sample();
    report.tasks = None;
    report.webhook.as_mut().unwrap().pending = None;
    let text = report.render(now, None);
    assert!(
        text.contains("\ntasks      database unavailable\n"),
        "{text}"
    );
    assert!(
        text.contains("\nwebhook    https://hooks.example.com — database unavailable\n"),
        "{text}"
    );
    // The other lines are as usual.
    let usual = sample().render(now, None);
    let changed: Vec<&str> = usual
        .lines()
        .filter(|l| !text.lines().any(|t| t == *l))
        .collect();
    assert_eq!(
        changed,
        [
            "tasks      1 queued · 2 processing · 1,204 completed · 3 failed · 7 cancelled · 2 deleted",
            "webhook    https://hooks.example.com — 0 pending deliveries",
        ]
    );
    assert_eq!(text.lines().count(), usual.lines().count());
    let json = serde_json::to_value(&report).unwrap();
    assert!(json["tasks"].is_null(), "{json}");
    assert!(json["webhook"]["pending"].is_null(), "{json}");
}

#[test]
fn renders_degraded_reasons_and_the_database_contact() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000_000 + 8_000);
    let mut report = sample();
    report.database = "surrealdb ws://db:8000 (apollo/apollo) (node a)".into();
    report.load = Some(Load {
        utilization: 0.95,
        weight: 1,
        degraded: vec!["load".into(), "database".into()],
        database: "stale".into(),
    });
    let text = report.render(now, None);
    assert!(
        text.contains("\nload       95% utilization, weight 1; degraded: load, database\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "\n  database   surrealdb ws://db:8000 (apollo/apollo) (node a) — contact stale\n"
        ),
        "{text}"
    );

    // An older server sends no load.
    let mut json = serde_json::to_value(sample()).unwrap();
    json.as_object_mut().unwrap().remove("load");
    let old: StatusReport = serde_json::from_value(json).unwrap();
    assert_eq!(old.load, None);
    let text = old.render(now, None);
    assert!(!text.contains("utilization"), "{text}");
}

#[test]
fn renders_the_blocklists_and_reads_reports_without_them() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000_000 + 8_000);
    let mut report = sample();
    let list = |list: &str, version, stored_version, sync_failures| Blocklist {
        list: list.into(),
        version,
        entries: 12_345,
        stored_version,
        sync_failures,
    };
    report.blocklists = Some(vec![
        list("known", Some(7), Some(7), 0),
        list("spam", Some(7), Some(9), 3),
        list("new", None, None, 1),
    ]);
    let text = report.render(now, None);
    for want in [
        "\nblocklist  known — version 7, 12,345 entries\n",
        "\nblocklist  spam — version 7, 12,345 entries; database at version 9; 3 failed syncs\n",
        "\nblocklist  new — not loaded; database version unknown; 1 failed syncs\n",
    ] {
        assert!(text.contains(want), "{want:?} in\n{text}");
    }

    // An older server sends none: no blocklist lines.
    let mut json = serde_json::to_value(&report).unwrap();
    json.as_object_mut().unwrap().remove("blocklists");
    let old: StatusReport = serde_json::from_value(json).unwrap();
    assert_eq!(old.blocklists, None);
    assert!(!old.render(now, None).contains("blocklist"));
}

#[test]
fn a_report_without_bulk_work_calls_its_queue_no_class() {
    let mut json = serde_json::to_value(sample()).unwrap();
    json.as_object_mut().unwrap().remove("bulk");
    json["queue"]
        .as_object_mut()
        .unwrap()
        .remove("items_waiting");
    let old: StatusReport = serde_json::from_value(json).unwrap();
    assert_eq!(old.bulk, None);
    let text = old.render(UNIX_EPOCH + Duration::from_secs(1_008_000), None);
    assert!(text.contains("\nqueue      3 items in flight"), "{text}");
    assert!(!text.contains("\nbulk "), "{text}");
}

#[test]
fn a_report_of_an_older_server_still_reads() {
    let mut report = sample();
    report.judges = vec![Judge {
        name: "profiles".into(),
        state: "ready".into(),
        reason: None,
        policy_revision: None,
        warnings: Vec::new(),
        queued: 2,
        unfinished: Some(3),
        max_queued: 64,
        running: 1,
        deadline_misses: 0,
    }];
    // It counts what runs and what waits in one number.
    let mut json = serde_json::to_value(&report).unwrap();
    for part in ["queue", "bulk"] {
        let part = json[part].as_object_mut().unwrap();
        assert!(part.remove("items_waiting").is_some());
    }
    let judge = json["judges"][0].as_object_mut().unwrap();
    assert!(judge.remove("unfinished").is_some());
    let old: StatusReport = serde_json::from_value(json).unwrap();
    let text = old.render(UNIX_EPOCH + Duration::from_secs(1_008_000), None);
    let work = "
queue      3 interactive items in flight (limit 1,024); 2 of 20 slots busy with them, 1 waiting
bulk       1,200 items in flight (limit 5,000); 10 of 20 slots busy with them and judges, 50 waiting
";
    assert!(text.contains(work), "{work:?} in\n{text}");
    let judge = "\njudge      profiles — ready, 2 queued (limit 64), 1 running\n";
    assert!(text.contains(judge), "{judge:?} in\n{text}");
}

#[test]
fn an_older_reader_finds_every_number_it_needs_in_a_new_report() {
    /// The queue and the bulk work as a reader of before `items_waiting` has
    /// them.
    #[derive(serde::Deserialize)]
    struct OldQueue {
        items_in_flight: usize,
        max_pending: usize,
        slots_total: usize,
        slots_busy: usize,
        slots_waiting: usize,
    }
    #[derive(serde::Deserialize)]
    struct OldBulk {
        items_in_flight: usize,
        max_pending: usize,
        slots_busy: usize,
        slots_waiting: usize,
    }
    #[derive(serde::Deserialize)]
    struct OldReport {
        queue: OldQueue,
        bulk: OldBulk,
    }
    let json = serde_json::to_string(&sample()).unwrap();
    let OldReport { queue: q, bulk: b } = serde_json::from_str(&json).unwrap();
    assert_eq!((q.items_in_flight, q.max_pending), (3, 1024));
    assert_eq!((q.slots_total, q.slots_busy, q.slots_waiting), (20, 2, 1));
    assert_eq!((b.items_in_flight, b.max_pending), (1200, 5000));
    assert_eq!((b.slots_busy, b.slots_waiting), (10, 50));
}

#[test]
fn renders_the_judges_and_reads_reports_without_them() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000_000 + 8_000);
    let mut report = sample();
    assert!(!report.render(now, None).contains("\njudge "));

    let judge = |name: &str, reason: Option<&str>, revision: Option<&str>| Judge {
        name: name.into(),
        state: if reason.is_some() {
            "unavailable".into()
        } else {
            "ready".into()
        },
        reason: reason.map(String::from),
        policy_revision: revision.map(|r| r.repeat(8)),
        warnings: Vec::new(),
        queued: 0,
        unfinished: Some(0),
        max_queued: 64,
        running: 0,
        deadline_misses: 0,
    };
    report.blocklists = Some(vec![Blocklist {
        list: "spam".into(),
        version: Some(7),
        entries: 1,
        stored_version: Some(7),
        sync_failures: 0,
    }]);
    report.judges = vec![
        Judge {
            queued: 2,
            unfinished: Some(3),
            deadline_misses: 1,
            ..judge(
                "other",
                Some("blocklist `known` isn't loaded"),
                Some("81c2d7e4"),
            )
        },
        Judge {
            warnings: vec!["first".into(), "second".into()],
            ..judge("profiles", None, Some("3f9a0c12"))
        },
        Judge {
            queued: 1200,
            unfinished: Some(1300),
            max_queued: 5000,
            running: 3,
            deadline_misses: 2,
            ..judge(
                "waiting",
                Some("the policy waits for the labels of `vit`"),
                None,
            )
        },
    ];
    let text = report.render(now, None);
    let want = "
blocklist  spam — version 7, 1 entries
judge      other — unavailable: blocklist `known` isn't loaded; 2 queued, 3 unfinished (limit 64), 0 running, 1 deadline miss, policy 81c2d7e4
judge      profiles — ready, 0 queued, 0 unfinished (limit 64), 0 running, policy 3f9a0c12
judge      waiting — unavailable: the policy waits for the labels of `vit`; 1,200 queued, 1,300 unfinished (limit 5,000), 3 running, 2 deadline misses
judge      profiles — warning: first
judge      profiles — warning: second
";
    assert!(text.contains(want), "{want:?} in\n{text}");

    // An older server sends no counts, or no judges at all.
    let mut json = serde_json::to_value(&report).unwrap();
    let counts = [
        "queued", "unfinished", "max_queued", "running", "deadline_misses",
    ];
    for judge in json["judges"].as_array_mut().unwrap() {
        let judge = judge.as_object_mut().unwrap();
        judge.retain(|key, _| !counts.contains(&key.as_str()));
    }
    let old: StatusReport = serde_json::from_value(json.clone()).unwrap();
    let text = old.render(now, None);
    let want = "\njudge      profiles — ready, policy 3f9a0c12\n";
    assert!(text.contains(want), "{want:?} in\n{text}");
    json.as_object_mut().unwrap().remove("judges");
    let old: StatusReport = serde_json::from_value(json).unwrap();
    assert_eq!(old.judges, []);
}

#[test]
fn reads_the_old_rss_bytes_field() {
    let m: Memory = serde_json::from_str(r#"{"rss_bytes": 1024, "limit_bytes": null}"#).unwrap();
    assert_eq!(m.used_bytes, Some(1024));
    let json = serde_json::to_value(&m).unwrap();
    assert_eq!(json["used_bytes"], 1024);
}

#[test]
fn renders_the_step_while_starting_and_reads_reports_without_a_phase() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000_000 + 8_000);
    let mut report = sample();
    report.phase = Some("starting".into());
    report.step = Some("loading models".into());
    let text = report.render(now, None);
    assert!(
        text.contains("\n  phase      starting (loading models)\n"),
        "{text}"
    );

    // An older server sends neither.
    let mut json = serde_json::to_value(sample()).unwrap();
    let fields = json.as_object_mut().unwrap();
    fields.remove("phase");
    fields.remove("step");
    let old: StatusReport = serde_json::from_value(json).unwrap();
    assert_eq!((old.phase, old.step), (None, None));
    let text = StatusReport {
        phase: None,
        ..sample()
    }
    .render(now, None);
    assert!(!text.contains("phase"), "{text}");
}

#[test]
fn rates_come_from_counter_deltas() {
    let prev = sample();
    let mut cur = sample();
    cur.models[0].classified += 90;
    let r = cur.rates_since(&prev, Duration::from_secs(2));
    assert_eq!(r.get("general"), Some(&45.0));

    // A restarted server (new pid) has reset counters: no rates.
    cur.pid += 1;
    assert!(cur.rates_since(&prev, Duration::from_secs(2)).is_empty());

    let now = UNIX_EPOCH + Duration::from_secs(1_000_000 + 8_000);
    let mut live = Rates::new();
    live.insert("general".into(), 45.0);
    let text = sample().render(now, Some(&live));
    assert!(text.contains("throughput 45.0 images/s"), "{text}");
    assert!(text.contains("RATE") && text.contains("45.0/s"), "{text}");
}

#[test]
fn renders_a_drained_server_and_reads_reports_without_it() {
    let now = UNIX_EPOCH + Duration::from_secs(1_000_000 + 8_000);
    let report = StatusReport {
        drained: Some(true),
        ..sample()
    };
    let text = report.render(now, None);
    assert!(
        text.contains("\n  phase      serving, drained (undo with apollo drain --undo)\n"),
        "{text}"
    );

    // An older server sends no `drained`.
    let mut json = serde_json::to_value(sample()).unwrap();
    json.as_object_mut().unwrap().remove("drained");
    let old: StatusReport = serde_json::from_value(json).unwrap();
    assert_eq!(old.drained, None);
    let text = old.render(now, None);
    assert!(text.contains("\n  phase      serving\n"), "{text}");
}

#[test]
fn renders_what_waits_per_place_and_reads_reports_without_it() {
    let now = UNIX_EPOCH + Duration::from_secs(1_008_000);
    let place = |name: &str, interactive, bulk, oldest_secs| Place {
        name: name.into(),
        interactive,
        bulk,
        oldest_secs,
    };
    let report = StatusReport {
        places: vec![place("any", 1200, 1, Some(185)), place("main", 0, 0, None)],
        ..sample()
    };
    let json = serde_json::to_value(&report).unwrap();
    let read: StatusReport = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(read, report);
    let lines = "
place      any — 1,200 interactive and 1 bulk waiting, the oldest for 3m 5s
place      main — nothing waiting
";
    let text = read.render(now, None);
    assert!(text.contains(lines), "{lines:?} in\n{text}");

    // An older server sends none.
    let mut json = json;
    assert!(json.as_object_mut().unwrap().remove("places").is_some());
    let old: StatusReport = serde_json::from_value(json).unwrap();
    assert_eq!(old.places, []);
    let text = old.render(now, None);
    assert!(!text.contains("\nplace "), "{text}");
}
