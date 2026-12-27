use std::collections::BTreeSet;
use std::net::IpAddr;

use apollo_domain::testing::DocsPage;
use apollo_engine::{
    BulkLoad, Database, JudgeState, JudgeStatus, Lifecycle, LoadSnapshot, ModelLoad, Preload, Step,
};
use axum::http::{HeaderMap, HeaderValue, Method, Uri, header};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use super::setup::{ago, ask_new, fetch, json_at, probe, read_to_close, spawn};
use crate::monitoring::allow::PeerAddr;
use crate::monitoring::health::checks::FORWARDING;
use crate::monitoring::health::{Checks, Limits};
use crate::testing::{ask, assert_plain, get};

#[tokio::test]
async fn livez_is_ok_in_every_phase_and_readyz_follows_the_phase() {
    let lc = Lifecycle::new();
    let addr = spawn(&lc, Limits::default()).await;
    // A starting step's answer ends with how long it has run (`0s`, or
    // more on a slow machine); `{s}` stands for that.
    let phases: [(&dyn Fn(), u16, &str); 7] = [
        (&|| {}, 503, "not ready: starting (opening database, {s})\n"),
        (
            &|| lc.starting(Step::ConfiguringAuth),
            503,
            "not ready: starting (configuring auth, {s})\n",
        ),
        (
            &|| lc.starting(Step::RecoveringTasks),
            503,
            "not ready: starting (recovering tasks, {s})\n",
        ),
        (
            &|| lc.starting(Step::LoadingModels),
            503,
            "not ready: starting (loading models, {s})\n",
        ),
        (&|| lc.serving(), 200, "ok\n"),
        (
            &|| {
                lc.drain();
            },
            503,
            "not ready: draining\n",
        ),
        (&|| lc.stopping(), 503, "not ready: stopping\n"),
    ];
    for (enter, status, body) in phases {
        enter();
        let phase = lc.phase();
        assert_eq!(get(addr, "/livez").await, (200, "ok\n".into()), "{phase:?}");
        for path in ["/readyz", "/", "/readyz/strict"] {
            let (got_status, got) = get(addr, path).await;
            assert_eq!(got_status, status, "{phase:?} {path}");
            let matches = match body.split_once("{s}") {
                Some((before, after)) => got
                    .strip_prefix(before)
                    .and_then(|rest| rest.strip_suffix(after))
                    .and_then(|secs| secs.strip_suffix('s'))
                    .is_some_and(|secs| secs.parse::<u64>().is_ok()),
                None => got == body,
            };
            assert!(matches, "{phase:?} {path}: {got:?}");
        }
    }
}

#[tokio::test]
async fn head_options_http_1_0_and_the_errors() {
    let lc = Lifecycle::new();
    lc.serving();
    let addr = spawn(&lc, Limits::default()).await;

    // HEAD: the GET answer's head, with no body.
    let (status, head, _) = ask_new(addr, "HEAD", "/readyz").await;
    assert_eq!(status, 200);
    assert!(head.contains("\r\ncontent-length: 3\r\n"), "{head}");
    assert_plain(&head);
    let (status, head, body) = ask_new(addr, "OPTIONS", "/livez").await;
    assert_eq!((status, body.as_str()), (200, "ok\n"));
    assert!(head.contains("\r\nallow: get, head, options\r\n"), "{head}");
    assert_plain(&head);
    for method in ["POST", "PUT", "DELETE"] {
        let (status, head, body) = ask_new(addr, method, "/readyz").await;
        assert_eq!(
            (status, body.as_str()),
            (405, "method not allowed\n"),
            "{method}"
        );
        assert!(head.contains("\r\nallow: get, head, options\r\n"), "{head}");
        assert_plain(&head);
    }
    for (method, path) in [("GET", "/nope"), ("POST", "/nope"), ("GET", "/readyz/")] {
        let (status, head, body) = ask_new(addr, method, path).await;
        assert_eq!(
            (status, body.as_str()),
            (404, "not found\n"),
            "{method} {path}"
        );
        assert_plain(&head);
    }

    // HTTP/1.0 with no Host: answered, then closed.
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /readyz HTTP/1.0\r\n\r\n")
        .await
        .unwrap();
    let answer = read_to_close(&mut stream).await;
    assert!(answer.starts_with("HTTP/1.0 200 OK\r\n"), "{answer}");
    assert!(answer.ends_with("\r\n\r\nok\n"), "{answer}");
}

#[tokio::test]
async fn ready_answers_say_degraded_and_strict_readiness_follows_the_database() {
    let lc = Lifecycle::new();
    lc.serving();
    let addr = spawn(&lc, Limits::default()).await;
    // Not shared, not busy.
    for path in ["/readyz", "/readyz/strict"] {
        assert_eq!(
            probe(addr, path).await,
            (200, "ok\n".into(), false),
            "{path}"
        );
    }

    let busy = LoadSnapshot {
        overloaded: true,
        ..LoadSnapshot::default()
    };
    lc.publish_load(busy.clone());
    for path in ["/readyz", "/", "/readyz/strict"] {
        assert_eq!(
            probe(addr, path).await,
            (200, "ok degraded: load\n".into(), true),
            "{path}"
        );
    }

    // A stale database: still ready, but not strictly.
    let stale = LoadSnapshot {
        database: Database::Stale {
            last_contact: ago(47),
        },
        ..busy
    };
    lc.publish_load(stale);
    assert_eq!(
        probe(addr, "/readyz").await,
        (200, "ok degraded: load,database\n".into(), true)
    );
    assert_eq!(
        probe(addr, "/readyz/strict").await,
        (503, "not ready: database (no contact 47s)\n".into(), false)
    );
    // HEAD says the same in its head.
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let (status, head, _) = ask(&mut stream, "HEAD", "/readyz").await;
    assert_eq!(status, 200);
    assert!(head.contains("\r\nx-envoy-degraded: 1\r\n"), "{head}");

    // The phase comes first.
    assert!(lc.drain());
    for path in ["/readyz", "/readyz/strict"] {
        assert_eq!(
            probe(addr, path).await,
            (503, "not ready: draining\n".into(), false),
            "{path}"
        );
    }
}

/// The judge `name` with as many queued and running tasks and deadline misses.
fn judge(name: &str, [queued, running, misses]: [usize; 3]) -> JudgeStatus {
    JudgeStatus {
        name: name.into(),
        state: JudgeState::Unavailable(format!("no list of {name}")),
        policy_revision: None,
        warnings: vec![format!("{name} is likely wrong")],
        queued,
        unfinished: queued + running,
        max_queued: 64,
        running,
        done: 0,
        failed: misses as u64,
        cancelled: 0,
        deadline_misses: misses as u64,
    }
}

#[tokio::test]
async fn load_answers_200_in_every_phase_with_only_its_fields() {
    let lc = Lifecycle::new();
    let addr = spawn(&lc, Limits::default()).await;
    let fields = |v: &Value| {
        let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    let expected = [
        "bulk", "database", "degraded", "drained", "items", "judges", "memory", "phase", "ready",
        "ready_strict", "sampled_ms_ago", "slots", "utilization", "weight",
    ];

    // Before the engine's first sample.
    let (status, body) = json_at(addr, "/load").await;
    assert_eq!(status, 200);
    assert_eq!(fields(&body), expected);
    assert_eq!(
        (&body["phase"], &body["ready"], &body["weight"]),
        (&json!("starting"), &json!(false), &json!(0))
    );
    assert_eq!(
        (&body["database"], &body["sampled_ms_ago"]),
        (&json!("n/a"), &Value::Null)
    );
    // Without judges, and without a limit on bulk work.
    assert_eq!(
        (&body["judges"], &body["bulk"]["max_pending"]),
        (
            &json!({ "queued": 0, "running": 0, "deadline_misses": 0 }),
            &json!(0)
        )
    );

    let sample = LoadSnapshot {
        sampled_at: Some(tokio::time::Instant::now()),
        utilization: 0.42,
        in_flight: 3,
        max_pending: 10,
        slots_total: 4,
        slots_busy: 2,
        slots_waiting: 1,
        bulk: BulkLoad {
            in_flight: 5,
            waiting: 4,
            max_pending: 9,
            slots_busy: 1,
            slots_waiting: 6,
        },
        memory: Some(0.5),
        judges: vec![
            judge("judge-marker-a", [2, 1, 3]),
            judge("judge-marker-b", [4, 1, 5]),
        ],
        models: vec![ModelLoad {
            label: "nsfw".into(),
            pinned: true,
            preload: Preload::Loaded,
            admitted: 3,
            max_pending: 4,
        }],
        ..LoadSnapshot::default()
    };
    lc.publish_load(sample.clone());
    lc.serving();
    let (status, mut body) = json_at(addr, "/load").await;
    assert_eq!(status, 200);
    let sampled = body["sampled_ms_ago"].take();
    assert!(sampled.as_u64().unwrap() < 1000, "{sampled}");
    assert_eq!(
        body,
        json!({
            "phase": "serving",
            "ready": true,
            "ready_strict": true,
            "drained": false,
            "degraded": [],
            "utilization": 0.42,
            "weight": 60,
            "items": { "in_flight": 3, "waiting": 1, "max_pending": 10, "free": 6 },
            "slots": { "total": 4, "busy": 2, "waiting": 1 },
            "bulk": { "in_flight": 5, "waiting": 4, "max_pending": 9, "slots_busy": 1, "slots_waiting": 6 },
            "judges": { "queued": 6, "running": 2, "deadline_misses": 8 },
            "memory": { "utilization": 0.5 },
            "database": "n/a",
            "sampled_ms_ago": null,
        })
    );
    // No model or judge names, no node id.
    for name in ["nsfw", "marker"] {
        assert!(!body.to_string().contains(name), "{body}");
    }

    // A stale database: ready but not strictly, weight 1.
    lc.publish_load(LoadSnapshot {
        database: Database::Stale {
            last_contact: ago(3),
        },
        ..sample
    });
    let (status, body) = json_at(addr, "/load").await;
    assert_eq!(status, 200);
    assert_eq!(
        (
            &body["ready"],
            &body["ready_strict"],
            &body["weight"],
            &body["degraded"],
            &body["database"]
        ),
        (
            &json!(true),
            &json!(false),
            &json!(1),
            &json!(["database"]),
            &json!("stale")
        )
    );
    let stops: [(&str, &dyn Fn()); 2] = [
        ("draining", &|| {
            lc.drain();
        }),
        ("stopping", &|| lc.stopping()),
    ];
    for (phase, enter) in stops {
        enter();
        let (status, body) = json_at(addr, "/load").await;
        assert_eq!(status, 200, "{phase}");
        assert_eq!(fields(&body), expected);
        assert_eq!(
            (&body["phase"], &body["weight"]),
            (&json!(phase), &json!(0))
        );
    }
}

#[tokio::test]
async fn a_drained_server_is_unready_with_weight_0_until_undone() {
    let lc = Lifecycle::new();
    lc.serving();
    lc.publish_load(LoadSnapshot {
        utilization: 0.42,
        ..LoadSnapshot::default()
    });
    let addr = spawn(&lc, Limits::default()).await;
    assert!(lc.set_drained(true));
    assert_eq!(get(addr, "/livez").await, (200, "ok\n".into()));
    for path in ["/readyz", "/", "/readyz/strict"] {
        assert_eq!(
            get(addr, path).await,
            (503, "not ready: drained\n".into()),
            "{path}"
        );
    }
    let (status, body) = json_at(addr, "/load").await;
    assert_eq!(status, 200);
    assert_eq!(
        (
            &body["phase"],
            &body["drained"],
            &body["ready"],
            &body["ready_strict"],
            &body["weight"]
        ),
        (
            &json!("serving"),
            &json!(true),
            &json!(false),
            &json!(false),
            &json!(0)
        )
    );
    let (status, body) = json_at(addr, "/readyz?verbose").await;
    assert_eq!((status, &body["reasons"]), (503, &json!(["drained"])));

    // Undone: ready, with its weight, again.
    assert!(lc.set_drained(false));
    assert_eq!(get(addr, "/readyz").await, (200, "ok\n".into()));
    let (_, body) = json_at(addr, "/load").await;
    assert_eq!(
        (&body["drained"], &body["ready"], &body["weight"]),
        (&json!(false), &json!(true), &json!(60))
    );
}

#[test]
fn verbose_details_go_only_to_a_local_peer_no_proxy_forwarded_for() {
    let lc = Lifecycle::new();
    lc.serving();
    let answer = |peer: IpAddr, path: &str, headers: &[&'static str]| {
        let mut map = HeaderMap::new();
        for name in headers {
            map.insert(*name, HeaderValue::from_static("192.0.2.7"));
        }
        let uri: Uri = path.parse().unwrap();
        let checks = Checks {
            lc: lc.clone(),
            peer,
        };
        let response = checks.respond(&Method::GET, &uri, &map);
        response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .to_string()
    };
    let mapped = PeerAddr("[::ffff:127.0.0.1]:1".parse().unwrap()).ip();
    for peer in ["127.0.0.1".parse().unwrap(), "::1".parse().unwrap(), mapped] {
        for path in [
            "/readyz?verbose",
            "/?verbose=1",
            "/readyz/strict?x=1&verbose",
        ] {
            assert_eq!(answer(peer, path, &[]), "application/json", "{peer} {path}");
        }
        assert_eq!(
            answer(peer, "/readyz?verbosely", &[]),
            "text/plain; charset=utf-8"
        );
        for header in FORWARDING {
            assert_eq!(
                answer(peer, "/readyz?verbose", &[header]),
                "text/plain; charset=utf-8",
                "{peer} {header}"
            );
        }
    }
    // Not exactly 127.0.0.1 or ::1: the query is ignored.
    for peer in ["127.0.0.2", "::2", "192.0.2.7", "10.0.0.1"] {
        let peer = peer.parse().unwrap();
        assert_eq!(
            answer(peer, "/readyz?verbose", &[]),
            "text/plain; charset=utf-8",
            "{peer}"
        );
    }
}

/// Why a judge is unavailable while its secret isn't the remembered one.
const SECRET_DIFFERS: &str = "the subject secret (key id `0a1b`) isn't the one the database \
                              remembers (key id `2c3d`); run `apollo accept-secret` to accept it";

#[tokio::test]
async fn verbose_details_over_a_connection() {
    let lc = Lifecycle::new();
    lc.serving();
    lc.publish_load(LoadSnapshot {
        sampled_at: Some(tokio::time::Instant::now()),
        database: Database::Stale {
            last_contact: ago(47),
        },
        models: vec![ModelLoad {
            label: "nsfw".into(),
            pinned: true,
            preload: Preload::Failed,
            admitted: 1,
            max_pending: 0,
        }],
        judges: vec![
            JudgeStatus {
                state: JudgeState::Ready,
                policy_revision: Some("5f0c".into()),
                warnings: vec![],
                ..judge("listings", [0, 0, 0])
            },
            JudgeStatus {
                state: JudgeState::Unavailable(SECRET_DIFFERS.into()),
                policy_revision: Some("a81e".into()),
                ..judge("profiles", [4, 2, 3])
            },
        ],
        generation: 3,
        restart_required: vec!["app.port".into()],
        ..LoadSnapshot::default()
    });
    let addr = spawn(&lc, Limits::default()).await;
    let (status, body) = json_at(addr, "/readyz/strict?verbose").await;
    assert_eq!(status, 503);
    assert_eq!(body["phase"], "serving");
    assert_eq!(body["step"], Value::Null);
    assert_eq!(body["reasons"], json!(["database (no contact 47s)"]));
    assert_eq!(
        body["models"],
        json!([{
            "model": "nsfw",
            "pinned": true,
            "preload": "failed",
            "admitted": 1,
            "max_pending": null,
        }])
    );
    assert_eq!(
        body["judges"],
        json!([
            {
                "judge": "listings",
                "state": "ready",
                "reason": null,
                "policy_revision": "5f0c",
                "queued": 0,
                "unfinished": 0,
                "max_queued": 64,
                "running": 0,
                "deadline_misses": 0,
                "warnings": [],
            },
            {
                "judge": "profiles",
                "state": "unavailable",
                "reason": SECRET_DIFFERS,
                "policy_revision": "a81e",
                "queued": 4,
                "unfinished": 6,
                "max_queued": 64,
                "running": 2,
                "deadline_misses": 3,
                "warnings": ["profiles is likely wrong"],
            },
        ])
    );
    assert_eq!(body["database"]["state"], "stale");
    assert_eq!(body["database"]["last_contact_secs"], 47);
    assert_eq!(body["load"]["weight"], 1);
    let (_, mut load) = json_at(addr, "/load").await;
    load["sampled_ms_ago"] = body["load"]["sampled_ms_ago"].clone();
    assert_eq!(body["load"], load);
    assert_eq!(
        load["judges"],
        json!({ "queued": 4, "running": 2, "deadline_misses": 3 })
    );
    assert_eq!(body["config_generation"], 3);
    assert_eq!(body["restart_required"], json!(["app.port"]));
    let (status, body) = json_at(addr, "/readyz?verbose").await;
    assert_eq!(
        (status, &body["reasons"]),
        (200, &json!(["database (no contact 47s)"]))
    );

    // Through a proxy: the plain answer.
    let (status, head, body) =
        fetch(addr, "/readyz?verbose", "x-forwarded-for: 192.0.2.7\r\n").await;
    assert_plain(&head);
    assert_eq!((status, body.as_str()), (200, "ok degraded: database\n"));
}

#[tokio::test]
async fn without_judges_the_verbose_details_have_an_empty_list() {
    let lc = Lifecycle::new();
    let addr = spawn(&lc, Limits::default()).await;
    let (status, body) = json_at(addr, "/readyz?verbose").await;
    assert_eq!((status, &body["judges"]), (503, &json!([])));
    lc.serving();
    lc.publish_load(LoadSnapshot::default());
    let (status, body) = json_at(addr, "/readyz?verbose").await;
    assert_eq!((status, &body["judges"]), (200, &json!([])));
}

#[tokio::test]
async fn no_judge_is_named_to_a_caller_who_does_not_get_the_details() {
    let local: IpAddr = "127.0.0.1".parse().unwrap();
    let remote: IpAddr = "192.0.2.7".parse().unwrap();
    let mut callers = vec![(remote, None)];
    callers.extend(FORWARDING.map(|name| (local, Some(name))));

    let lc = Lifecycle::new();
    lc.publish_load(LoadSnapshot {
        overloaded: true,
        database: Database::Stale {
            last_contact: ago(47),
        },
        judges: vec![judge("judge-marker", [2, 1, 3])],
        ..LoadSnapshot::default()
    });
    let answer = async |peer, header: Option<&'static str>, method: &Method, path: &str| {
        let mut headers = HeaderMap::new();
        if let Some(name) = header {
            headers.insert(name, HeaderValue::from_static("192.0.2.7"));
        }
        let checks = Checks {
            lc: lc.clone(),
            peer,
        };
        let (head, body) = checks
            .respond(method, &path.parse().unwrap(), &headers)
            .into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        format!("{:?} {}", head.headers, String::from_utf8_lossy(&body))
    };
    let phases: [&dyn Fn(); 3] = [&|| {}, &|| lc.serving(), &|| lc.stopping()];
    for enter in phases {
        enter();
        for path in ["/livez", "/readyz", "/", "/readyz/strict", "/load", "/nope"] {
            for method in [Method::GET, Method::OPTIONS, Method::POST] {
                for (peer, header) in &callers {
                    let verbose = format!("{path}?verbose");
                    let got = answer(*peer, *header, &method, &verbose).await;
                    assert!(!got.contains("marker"), "{method} {path} {header:?}: {got}");
                }
                // A local peer that doesn't ask for them.
                let got = answer(local, None, &method, path).await;
                assert!(!got.contains("marker"), "{method} {path}: {got}");
            }
        }
        let details = answer(local, None, &Method::GET, "/readyz?verbose").await;
        assert!(details.contains("judge-marker"), "{details}");
    }
}

#[tokio::test]
async fn a_judge_shows_its_name_state_reason_revision_and_warnings_and_no_other_text() {
    let lc = Lifecycle::new();
    lc.serving();
    lc.publish_load(LoadSnapshot {
        judges: vec![JudgeStatus {
            name: "marker-name".into(),
            state: JudgeState::Unavailable("marker-reason".into()),
            policy_revision: Some("marker-revision".into()),
            warnings: vec!["marker-warning".into()],
            ..judge("", [2, 1, 3])
        }],
        ..LoadSnapshot::default()
    });
    let addr = spawn(&lc, Limits::default()).await;

    let (_, mut details) = json_at(addr, "/readyz?verbose").await;
    let shown = details["judges"][0].take();
    let texts: Vec<(&str, &Value)> = shown
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, value)| !value.is_number())
        .map(|(key, value)| (key.as_str(), value))
        .collect();
    assert_eq!(
        texts,
        [
            ("judge", &json!("marker-name")),
            ("policy_revision", &json!("marker-revision")),
            ("reason", &json!("marker-reason")),
            ("state", &json!("unavailable")),
            ("warnings", &json!(["marker-warning"])),
        ]
    );
    let (_, load) = json_at(addr, "/load").await;
    for rest in [details, load] {
        assert!(!rest.to_string().contains("marker"), "{rest}");
    }
}

#[tokio::test]
async fn an_instance_whose_judges_are_all_unavailable_is_live_and_ready() {
    let lc = Lifecycle::new();
    lc.serving();
    lc.publish_load(LoadSnapshot {
        judges: vec![judge("listings", [0, 0, 0]), judge("profiles", [0, 0, 7])],
        ..LoadSnapshot::default()
    });
    let addr = spawn(&lc, Limits::default()).await;
    for path in ["/livez", "/readyz", "/", "/readyz/strict"] {
        assert_eq!(
            probe(addr, path).await,
            (200, "ok\n".into(), false),
            "{path}"
        );
    }
    let (status, body) = json_at(addr, "/readyz?verbose").await;
    assert_eq!((status, &body["reasons"]), (200, &json!([])));
}

/// The keys of `value`, those of the objects in it as paths; a list stands for
/// the keys of its first element.
fn key_paths(value: &Value) -> BTreeSet<String> {
    let nested = |key: &str, value: &Value| {
        let below = key_paths(value).into_iter();
        below
            .map(|path| format!("{key}.{path}"))
            .collect::<Vec<_>>()
    };
    match value {
        Value::Object(entries) => entries
            .iter()
            .flat_map(|(key, value)| [vec![key.clone()], nested(key, value)].concat())
            .collect(),
        Value::Array(list) => list.first().map(key_paths).unwrap_or_default(),
        _ => BTreeSet::new(),
    }
}

#[tokio::test]
async fn the_json_samples_of_the_operations_page_have_the_keys_of_the_answers() {
    let lc = Lifecycle::new();
    lc.serving();
    lc.publish_load(LoadSnapshot {
        models: vec![ModelLoad {
            label: "nsfw".into(),
            pinned: true,
            preload: Preload::Loaded,
            admitted: 0,
            max_pending: 4,
        }],
        judges: vec![judge("profiles", [0, 0, 0])],
        ..LoadSnapshot::default()
    });
    let addr = spawn(&lc, Limits::default()).await;
    let (_, load) = json_at(addr, "/load").await;
    let (_, details) = json_at(addr, "/readyz?verbose").await;

    let samples = DocsPage::read("operations.md").blocks("json");
    let [load_sample, details_sample] = samples.as_slice() else {
        panic!("the page has {} JSON samples, not 2", samples.len());
    };
    let shown: Value = serde_json::from_str(&load_sample.text).unwrap();
    assert_eq!(key_paths(&shown), key_paths(&load));
    // The details show the load figure as `{…}`.
    let shown = details_sample.text.replace("{…}", &load_sample.text);
    let mut shown: Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(key_paths(&shown), key_paths(&details));

    shown["judges"][0]["revision"] = json!(null);
    assert_ne!(key_paths(&shown), key_paths(&details));
}
