//! The HAProxy agent (`[health].agent_port`), for `agent-check`: on each
//! connection it sends one line and closes.
//!
//! - Ready: `up ready NN%`. `up` undoes a down state (if HAProxy's own health
//!   checks pass too), `ready` ends a drain, and `NN%` is the
//!   [weight](Lifecycle::weight), as a share of the server's configured
//!   weight.
//! - Not ready (starting, draining, or drained with `apollo drain`): `drain`,
//!   so HAProxy sends no new connections.
//! - Stopping: the port is closed. HAProxy keeps the state an agent it can't
//!   reach reported last.
//!
//! It never sends `down` or `maint`: HAProxy's own health checks decide that.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use apollo_config::Allowlist;
use apollo_engine::{Lifecycle, Phase};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

use crate::ext::LifecycleExt;
use crate::monitoring::allow::{Bound, Guard};

/// How long a connection stays open after its line, for the checker to read
/// it and close.
const LINGER: Duration = Duration::from_secs(2);
/// Connections open at once. More wait, unaccepted, until one closes.
const MAX_CONNECTIONS: usize = 64;

/// Serve the agent on `port` (0: not at all) of the health listener's
/// address `health`, to the peers `list` admits, until `lc` stops. Call it
/// inside the runtime. Returns the address it serves on.
pub(crate) async fn start(
    health: SocketAddr, port: u16, list: Option<Arc<Allowlist>>, lc: &Lifecycle,
) -> anyhow::Result<Option<SocketAddr>> {
    if port == 0 {
        return Ok(None);
    }
    let addr = agent_addr(health, port);
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding the HAProxy agent on {addr}"))?;
    let bound = Bound::of(&listener).context("reading the agent's socket")?;
    if let Some(list) = &list {
        // Its warnings were logged for the health port, on the same address.
        bound.check("health.allow", list)?;
    }
    tracing::info!(%addr, "serving the HAProxy agent (agent-check)");
    tracing::info!("{}", bound.describe("agent", list.as_deref()));
    let counter = lc.clone();
    let guard = Guard::new(
        "agent",
        "[health].allow",
        bound.local,
        Arc::new(move || list.clone()),
        Arc::new(move |listener| counter.note_refused(listener)),
    );
    tokio::spawn(serve(listener, guard, lc.clone()));
    Ok(Some(bound.local))
}

/// The health listener's address `health` on `port`, with its IPv6 scope
/// (`fe80::1%eth0`) kept: a link-local address can't be bound without it.
fn agent_addr(health: SocketAddr, port: u16) -> SocketAddr {
    let mut addr = health;
    addr.set_port(port);
    addr
}

/// Answer the agent's checks on `listener`, from the peers `guard` admits,
/// until `lc` is stopping; then close it.
async fn serve(mut listener: TcpListener, guard: Guard, lc: Lifecycle) {
    let open = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let stopping = lc.reached(Phase::Stopping);
    tokio::pin!(stopping);
    loop {
        let next = async {
            // At the cap, accept nothing until a connection closes.
            let slot = Arc::clone(&open).acquire_owned().await;
            // Admitted by `[health].allow`, which holds until a restart.
            (slot, guard.accept(&mut listener).await.0)
        };
        let (slot, stream) = tokio::select! {
            biased;
            () = &mut stopping => return,
            next = next => next,
        };
        let Ok(slot) = slot else {
            return;
        };
        let line = lc.agent_line();
        tokio::spawn(async move {
            answer(stream, &line).await;
            drop(slot);
        });
    }
}

/// Send `line`, then wait for the checker to close, reading whatever it
/// sends (`agent-send`): closing with unread data would reset the
/// connection, which can cost the checker the line.
async fn answer(mut stream: TcpStream, line: &str) {
    let _ = tokio::time::timeout(LINGER, async {
        stream.write_all(line.as_bytes()).await?;
        stream.shutdown().await?;
        let mut sink = [0u8; 256];
        while stream.read(&mut sink).await? > 0 {}
        std::io::Result::Ok(())
    })
    .await;
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io;
    use std::time::Instant;

    use apollo_config::Config;
    use apollo_domain::MediaKind;
    use apollo_domain::plan::PlanChoice;
    use apollo_domain::privacy::SubjectSecret;
    use apollo_domain::subject::{Subject, SubjectField};
    use apollo_domain::task::{RunProfile, WorkClass};
    use apollo_engine::submit::{ClassifySubmission, Content, JudgeSubmission};
    use apollo_engine::testing::{Stalled, offline_engine_with_secret};
    use apollo_engine::{Engine, JudgeState, LoadSnapshot, OwnerScope};

    use super::*;
    use crate::testing::{closed, db_in, engine_in, health_config, start_with_agent};

    /// Serve the agent for `lc` on a loopback port, to everyone.
    async fn spawn(lc: &Lifecycle) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let guard = Guard::new(
            "agent",
            "[health].allow",
            addr,
            Arc::new(|| None),
            Arc::new(|_| {}),
        );
        tokio::spawn(serve(listener, guard, lc.clone()));
        addr
    }

    /// What the agent at `addr` says, after `send` (as `agent-send` would),
    /// up to its close (an orderly one: a reset fails).
    async fn ask(addr: SocketAddr, send: &[u8]) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(send).await.unwrap();
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(1), stream.read_to_string(&mut answer))
            .await
            .expect("closed after the line")
            .unwrap();
        answer
    }

    #[test]
    fn the_agent_binds_the_health_address_on_its_own_port() {
        use std::net::SocketAddrV6;
        // Link-local, with its zone: only the port changes.
        let health = SocketAddr::V6(SocketAddrV6::new("fe80::1".parse().unwrap(), 9465, 3, 7));
        let SocketAddr::V6(agent) = agent_addr(health, 9466) else {
            panic!("not IPv6");
        };
        assert_eq!(
            (
                *agent.ip(),
                agent.port(),
                agent.flowinfo(),
                agent.scope_id()
            ),
            ("fe80::1".parse::<std::net::Ipv6Addr>().unwrap(), 9466, 3, 7)
        );
        let health = SocketAddr::from(([10, 0, 0, 5], 9465));
        assert_eq!(
            agent_addr(health, 9466),
            SocketAddr::from(([10, 0, 0, 5], 9466))
        );
    }

    #[tokio::test]
    async fn each_connection_gets_one_line_then_a_close() {
        let lc = Lifecycle::new();
        let addr = spawn(&lc).await;
        assert_eq!(ask(addr, b"").await, "drain\n");
        lc.serving();
        assert_eq!(ask(addr, b"").await, "up ready 100%\n");
        lc.publish_load(LoadSnapshot {
            utilization: 0.42,
            ..LoadSnapshot::default()
        });
        // What the checker sends is read and ignored.
        assert_eq!(ask(addr, b"hello\n").await, "up ready 60%\n");
        assert!(lc.drain());
        assert_eq!(ask(addr, b"").await, "drain\n");
    }

    /// `profiles` judges a field that `bert` screens, whose folder `{dir}`
    /// holds no model: it is never loaded.
    const JUDGED: &str = r#"
        [app]
        max_memory = "0"
        max_pending = 2
        max_pending_bulk = 1
        [models.bert]
        architecture = "bert"
        path = "{dir}"
        id2label = { 0 = "ok", 1 = "toxic" }
        [[plans.classify.stages]]
        steps = [{ model = "bert" }]
        [judges.profiles]
        policy = "profiles.toml"
        max_queued = 1
    "#;

    const POLICY: &str = r#"
        fields = ["bio"]
        [[screens.text.stages]]
        steps = [{ model = "bert" }]
        [[sets]]
        id = "conduct"
        kind = "multi"
        about = "content"
        [[sets.labels]]
        id = "harassment"
        severity = 60
        review_from = 0.5
        evidence = [{ model = "bert", label = "toxic", trigger = 0.8 }]
    "#;

    /// Classify of a text by the plan `classify` as work of `class`.
    async fn classify(engine: &Engine, class: WorkClass) {
        let text = engine.uploads().stage(MediaKind::Text, b"hello".to_vec());
        let submission = ClassifySubmission {
            plan: PlanChoice::Named("classify".into()),
            content: Content::Data(text.await.unwrap()),
            profile: RunProfile::Normal,
            class,
            request_id: None,
            metadata: BTreeMap::new(),
            expected_blake3: None,
            expected_size: None,
        };
        engine.classify(submission, None).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn full_bulk_and_judge_limits_keep_the_line_at_100() {
        let dir = tempfile::tempdir().unwrap();
        let toml = JUDGED.replace("{dir}", &dir.path().to_string_lossy());
        let mut config = toml.parse::<Config>().unwrap();
        config.app.cache_dir = Some(dir.path().to_string_lossy().into_owned());
        let judge = config.judges.get_mut("profiles").unwrap();
        judge.set_policy_text(POLICY);
        config.validate().unwrap();
        let (store, gate) = Stalled::new(Arc::new(db_in(dir.path()).await));
        // Every run waits before it reaches a model.
        gate.hold_call("results");
        let lc = Lifecycle::new();
        lc.serving();
        let secret = SubjectSecret::from_file_bytes("1".repeat(32).as_bytes()).unwrap();
        let engine = offline_engine_with_secret(
            Arc::new(config),
            Arc::new(store),
            None,
            "n".into(),
            lc.clone(),
            Some(secret),
        )
        .unwrap();
        let addr = spawn(&lc).await;
        let mut load = lc.subscribe_load();
        let ready = |l: &Arc<LoadSnapshot>| l.judges[0].state == JudgeState::Ready;
        load.wait_for(ready).await.unwrap();

        classify(&engine, WorkClass::Bulk).await;
        let bio = SubjectField {
            name: "bio".parse().unwrap(),
            text: "hello".into(),
        };
        let judged = JudgeSubmission {
            judge: "profiles".parse().unwrap(),
            subject_key: "user-1".to_string().try_into().unwrap(),
            subject: Subject {
                fields: vec![bio],
                ..Subject::default()
            },
            metadata: BTreeMap::new(),
            passthrough: BTreeMap::new(),
            request_id: None,
            deadline_seconds: None,
        };
        let judged = engine.judge(judged, None, &OwnerScope::All).await;
        judged.unwrap();
        let full = |l: &Arc<LoadSnapshot>| {
            let judge = &l.judges[0];
            l.bulk.in_flight == l.bulk.max_pending && judge.unfinished == judge.max_queued
        };
        let sample = load.wait_for(full).await.unwrap().clone();
        assert!(!sample.overloaded);
        assert_eq!(ask(addr, b"").await, "up ready 100%\n");

        // One interactive task of the two it may have.
        classify(&engine, WorkClass::Interactive).await;
        load.wait_for(|l| l.in_flight == 1).await.unwrap();
        assert_eq!(ask(addr, b"").await, "up ready 50%\n");
    }

    #[tokio::test]
    async fn the_port_closes_once_stopping() {
        let lc = Lifecycle::new();
        lc.serving();
        let addr = spawn(&lc).await;
        assert!(lc.drain());
        assert_eq!(ask(addr, b"").await, "drain\n");
        lc.stopping();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match TcpStream::connect(addr).await {
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => break,
                // Still open, or queued just as it closed (then reset).
                other => assert!(Instant::now() < deadline, "still open: {other:?}"),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_peer_not_in_health_allow_is_reset_at_the_agent_port() {
        let dir = tempfile::tempdir().unwrap();
        let lc = Lifecycle::new();
        lc.serving();
        let (_, agent) = start_with_agent("allow = [\"127.0.0.2\"]\n", &lc).await;
        let stream = TcpStream::connect(agent).await.unwrap();
        // Reset at accept: no line.
        assert!(closed(stream).await);

        let (engine, _) = engine_in(&dir, &lc, false).await;
        let text = engine.metrics_text().await;
        let refused: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("apollo_listener_refused_total"))
            .collect();
        assert_eq!(
            refused,
            [
                "apollo_listener_refused_total{listener=\"agent\"} 1",
                "apollo_listener_refused_total{listener=\"health\"} 0",
                "apollo_listener_refused_total{listener=\"metrics\"} 0"
            ]
        );
    }

    #[tokio::test]
    async fn a_peer_in_health_allow_gets_the_line() {
        let lc = Lifecycle::new();
        let (_, agent) = start_with_agent("allow = [\"127.0.0.1\"]\n", &lc).await;
        assert_eq!(ask(agent, b"").await, "drain\n");
    }

    #[tokio::test]
    async fn agent_port_0_starts_nothing() {
        let lc = Lifecycle::new();
        let health = SocketAddr::from(([127, 0, 0, 1], 9465));
        assert_eq!(start(health, 0, None, &lc).await.unwrap(), None);

        // Nor does an agent_port without [health].
        let mut config = health_config("agent_port = 9466\n");
        config.health.enabled = false;
        assert!(
            crate::monitoring::health::start(&config, &lc)
                .await
                .unwrap()
                .is_none()
        );
    }
}
