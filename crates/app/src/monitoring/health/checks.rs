use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use apollo_engine::{Lifecycle, LoadSnapshot, Phase};
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, Response, StatusCode, Uri, header};
use serde_json::{Value, json};

use crate::ext::{DatabaseExt, PhaseExt};
use crate::status::dto::Judge;

/// The methods every path answers.
const ALLOW: &str = "GET, HEAD, OPTIONS";

/// Headers a proxy adds: a request with one may come from anywhere, whatever
/// its TCP peer.
pub(super) const FORWARDING: [&str; 4] = ["forwarded", "x-forwarded-for", "x-real-ip", "via"];

/// What a path asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Probe {
    Live,
    Ready,
    Strict,
    Load,
}

impl Probe {
    fn at(path: &str) -> Option<Self> {
        match path {
            "/livez" => Some(Self::Live),
            "/readyz" | "/" => Some(Self::Ready),
            "/readyz/strict" => Some(Self::Strict),
            "/load" => Some(Self::Load),
            _ => None,
        }
    }
}

/// Answers one connection's probes.
pub(super) struct Checks {
    pub(super) lc: Lifecycle,
    /// Who asks.
    pub(super) peer: IpAddr,
}

impl Checks {
    /// The answer to `method` on `uri` from the peer, as the lifecycle
    /// stands now. The `Host` header is ignored, and the query but for
    /// `verbose`.
    pub(super) fn respond(
        &self, method: &Method, uri: &Uri, headers: &HeaderMap,
    ) -> Response<Body> {
        let Some(probe) = Probe::at(uri.path()) else {
            return Self::reply(StatusCode::NOT_FOUND, "not found\n".into());
        };
        let allowed = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
        let mut response = if !allowed {
            Self::reply(
                StatusCode::METHOD_NOT_ALLOWED,
                "method not allowed\n".into(),
            )
        } else {
            match probe {
                Probe::Live => Self::reply(StatusCode::OK, "ok\n".into()),
                Probe::Load => Self::reply_json(StatusCode::OK, &self.load_body(&self.lc.load())),
                Probe::Ready | Probe::Strict => {
                    let verbose = Self::wants_verbose(uri) && self.may_see_details(headers);
                    self.readiness(probe == Probe::Strict, verbose)
                }
            }
        };
        if !allowed || *method == Method::OPTIONS {
            let allow = HeaderValue::from_static(ALLOW);
            response.headers_mut().insert(header::ALLOW, allow);
        }
        response
    }

    /// `/readyz` (or with `strict`, `/readyz/strict`): `ok`, `ok degraded:
    /// load,database`, or `not ready: …`; with `verbose`, the details as JSON.
    fn readiness(&self, strict: bool, verbose: bool) -> Response<Body> {
        let lc = &self.lc;
        let load = lc.load();
        let phase_reason = lc
            .phase()
            .not_ready_reason(lc.drained(), lc.since().elapsed());
        let database_reason = load.database.stale_reason();
        let reason = match &phase_reason {
            Some(reason) => Some(reason),
            None if strict => database_reason.as_ref(),
            None => None,
        };
        let status = match reason {
            Some(_) => StatusCode::SERVICE_UNAVAILABLE,
            None => StatusCode::OK,
        };
        let degraded = load.degraded();
        let mut response = if verbose {
            let reasons: Vec<&String> = phase_reason.iter().chain(&database_reason).collect();
            Self::reply_json(status, &self.verbose_body(&load, &reasons))
        } else {
            let body = match reason {
                Some(reason) => format!("not ready: {reason}\n"),
                None if degraded.is_empty() => "ok\n".into(),
                None => format!("ok degraded: {}\n", degraded.join(",")),
            };
            Self::reply(status, body)
        };
        if status == StatusCode::OK && !degraded.is_empty() {
            let flag = HeaderValue::from_static("1");
            response.headers_mut().insert("x-envoy-degraded", flag);
        }
        response
    }

    /// Whether the peer may see the details: exactly 127.0.0.1 or ::1, with no
    /// header a proxy adds.
    fn may_see_details(&self, headers: &HeaderMap) -> bool {
        let local = self.peer == IpAddr::V4(Ipv4Addr::LOCALHOST)
            || self.peer == IpAddr::V6(Ipv6Addr::LOCALHOST);
        local && !FORWARDING.iter().any(|name| headers.contains_key(*name))
    }

    /// The `/load` body: the instance's load figure, without model or judge
    /// names or the node id.
    fn load_body(&self, load: &LoadSnapshot) -> Value {
        // One reading of the state, so the fields agree.
        let (phase, drained) = (self.lc.phase(), self.lc.drained());
        let ready = phase.ready(drained);
        json!({
            "phase": phase.name(),
            "ready": ready,
            "ready_strict": load.ready_strict(ready),
            "drained": drained,
            "degraded": load.degraded(),
            "utilization": rounded(load.utilization),
            "weight": load.weight(ready),
            "items": {
                "in_flight": load.in_flight,
                "waiting": load.slots_waiting,
                "max_pending": load.max_pending,
                "free": load.free(),
            },
            "slots": {
                "total": load.slots_total,
                "busy": load.slots_busy,
                "waiting": load.slots_waiting,
            },
            "bulk": {
                "in_flight": load.bulk.in_flight,
                "waiting": load.bulk.waiting,
                "max_pending": load.bulk.max_pending,
                "slots_busy": load.bulk.slots_busy,
                "slots_waiting": load.bulk.slots_waiting,
            },
            "judges": {
                "queued": load.judges.iter().map(|j| j.queued).sum::<usize>(),
                "running": load.judges.iter().map(|j| j.running).sum::<usize>(),
                "deadline_misses": load.judges.iter().map(|j| j.deadline_misses).sum::<u64>(),
            },
            "memory": { "utilization": load.memory.map(rounded) },
            "database": load.database.name(),
            "sampled_ms_ago": load.sampled_at.map(|at| at.elapsed().as_millis() as u64),
        })
    }

    /// The `?verbose` body: why it isn't ready (`reasons`), each model's load,
    /// each judge, the database, the load figure and the config in force.
    fn verbose_body(&self, load: &LoadSnapshot, reasons: &[&String]) -> Value {
        let phase = self.lc.phase();
        let models: Vec<Value> = load
            .models
            .iter()
            .map(|m| {
                json!({
                    "model": m.label,
                    "pinned": m.pinned,
                    "preload": m.preload.name(),
                    "admitted": m.admitted,
                    "max_pending": (m.max_pending > 0).then_some(m.max_pending),
                })
            })
            .collect();
        let judges: Vec<Value> = load
            .judges
            .iter()
            .cloned()
            .map(Judge::from)
            .map(|j| {
                json!({
                    "judge": j.name,
                    "state": j.state,
                    "reason": j.reason,
                    "policy_revision": j.policy_revision,
                    "queued": j.queued,
                    "unfinished": j.unfinished,
                    "max_queued": j.max_queued,
                    "running": j.running,
                    "deadline_misses": j.deadline_misses,
                    "warnings": j.warnings,
                })
            })
            .collect();
        let sampled = load.sampled_at.is_some();
        json!({
            "phase": phase.name(),
            "step": match phase {
                Phase::Starting(step) => Some(step.name()),
                _ => None,
            },
            "since_secs": self.lc.since().elapsed().as_secs(),
            "reasons": reasons,
            "models": models,
            "judges": judges,
            "database": {
                "state": load.database.name(),
                "last_contact_secs": load.database.last_contact().map(|at| at.elapsed().as_secs()),
            },
            "load": self.load_body(load),
            "config_generation": sampled.then_some(load.generation),
            "restart_required": load.restart_required,
        })
    }

    /// Whether the query asks for `verbose`.
    fn wants_verbose(uri: &Uri) -> bool {
        uri.query().is_some_and(|query| {
            query
                .split('&')
                .any(|pair| pair.split('=').next() == Some("verbose"))
        })
    }

    /// A plain-text answer that no cache keeps.
    fn reply(status: StatusCode, body: String) -> Response<Body> {
        Self::answer(status, body, "text/plain; charset=utf-8")
    }

    /// A JSON answer that no cache keeps.
    fn reply_json(status: StatusCode, body: &Value) -> Response<Body> {
        Self::answer(status, format!("{body}\n"), "application/json")
    }

    fn answer(status: StatusCode, body: String, content_type: &'static str) -> Response<Body> {
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = status;
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }
}

/// `v` to 3 decimals.
fn rounded(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}
