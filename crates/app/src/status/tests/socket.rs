use std::path::{Path, PathBuf};

use super::sample::{outcome, sample};
use crate::status::dto::Reply;
use crate::status::{
    BoundSocket, Client, DrainOutcome, Server, SocketGuard, SocketPath, StatusReport,
};

#[cfg(unix)]
#[tokio::test]
async fn socket_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = SocketPath::from(dir.path().join("s.sock"));
    let report = sample();
    let served = report.clone();
    let drained = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let guard = Server::new(
        move || {
            let r = served.clone();
            async move { Ok(r) }
        },
        || async { Ok(outcome()) },
        move |on| {
            use std::sync::atomic::Ordering;
            let changed = drained.swap(on, Ordering::SeqCst) != on;
            DrainOutcome {
                drained: on,
                changed,
                phase: "serving".into(),
                ready: !on,
            }
        },
    )
    .serve(&path)
    .unwrap();

    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let p = path.clone();
    let got = tokio::task::spawn_blocking(move || Client::new(vec![p]).status())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, report);

    let p = path.clone();
    let reloaded = tokio::task::spawn_blocking(move || Client::new(vec![p]).reload())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded, outcome());

    for (on, changed) in [(true, true), (true, false), (false, true), (false, false)] {
        let p = path.clone();
        let got = tokio::task::spawn_blocking(move || Client::new(vec![p]).drain(on))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            got,
            DrainOutcome {
                drained: on,
                changed,
                phase: "serving".into(),
                ready: !on,
            },
            "drain {on}"
        );
    }

    // A client that sends nothing (an older `apollo status`) gets a report.
    let p = path.clone();
    let old = tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut stream = std::os::unix::net::UnixStream::connect(&p).unwrap();
        let mut body = String::new();
        stream.read_to_string(&mut body).unwrap();
        body
    })
    .await
    .unwrap();
    let reply: Reply = serde_json::from_str(&old).unwrap();
    assert_eq!(reply.status, Some(report));

    drop(guard);
    assert!(!path.exists(), "socket removed on shutdown");
}

#[cfg(unix)]
#[tokio::test]
async fn server_errors_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let path = SocketPath::from(dir.path().join("s.sock"));
    let _guard = Server::new(
        || async { Err(anyhow::anyhow!("database is locked")) },
        || async { Err(anyhow::anyhow!("model 'x': unknown strategy")) },
        |_| unreachable!("not asked"),
    )
    .serve(&path)
    .unwrap();
    let p = path.clone();
    let err = tokio::task::spawn_blocking(move || Client::new(vec![p]).status())
        .await
        .unwrap()
        .unwrap_err()
        .to_string();
    assert!(err.contains("database is locked"), "{err}");
    let p = path.clone();
    let err = tokio::task::spawn_blocking(move || Client::new(vec![p]).reload())
        .await
        .unwrap()
        .unwrap_err()
        .to_string();
    assert!(err.contains("not reloaded: model 'x'"), "{err}");
}

#[cfg(unix)]
#[tokio::test]
async fn an_older_server_says_it_cannot_drain() {
    // An older server answers every line with a report.
    let dir = tempfile::tempdir().unwrap();
    let path = SocketPath::from(dir.path().join("s.sock"));
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut line = [0u8; 64];
            let _ = stream.read(&mut line).await;
            let reply = Reply {
                status: Some(sample()),
                ..Default::default()
            };
            let body = serde_json::to_vec(&reply).unwrap();
            let _ = stream.write_all(&body).await;
            let _ = stream.shutdown().await;
        }
    });
    for on in [true, false] {
        let p = path.clone();
        let err = tokio::task::spawn_blocking(move || Client::new(vec![p]).drain(on))
            .await
            .unwrap()
            .unwrap_err()
            .to_string();
        assert_eq!(
            err, "this server is too old for `apollo drain`; nothing changed",
            "drain {on}"
        );
    }
}

#[cfg(unix)]
#[test]
fn drain_fails_when_no_server_answers() {
    let dir = tempfile::tempdir().unwrap();
    let path = SocketPath::from(dir.path().join("s.sock"));
    let err = format!("{:#}", Client::new(vec![path]).drain(true).unwrap_err());
    assert!(err.starts_with("connecting to "), "{err}");
}

#[test]
fn clients_look_in_the_state_dir_then_the_runtime_dir() {
    let state = Path::new("/home/a/.local/state/apollo");
    let primary = SocketPath::from(state.join("apollo.sock"));
    assert_eq!(
        SocketPath::candidates(state, Some(Path::new("/run/user/1000"))),
        [
            primary.clone(),
            PathBuf::from("/run/user/1000/apollo/apollo.sock").into()
        ]
    );
    // No runtime dir (systemd, sudo, cron): the state dir alone.
    assert_eq!(SocketPath::candidates(state, None), vec![primary.clone()]);
    // A runtime dir that is the state dir's parent: one path, tried once.
    assert_eq!(
        SocketPath::candidates(state, Some(Path::new("/home/a/.local/state"))),
        [primary]
    );
}

/// A directory in `tmp` whose `apollo.sock` is `len` bytes long, or
/// `None` when `tmp` is too long for that.
fn dir_with_socket_len(tmp: &Path, len: usize) -> Option<PathBuf> {
    let used = tmp.as_os_str().len() + "/".len() + "/apollo.sock".len();
    let name = len.checked_sub(used).filter(|&n| n > 0)?;
    Some(tmp.join("d".repeat(name)))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_socket_path_too_long_to_bind_is_caught_up_front() {
    let max = if cfg!(target_os = "linux") { 107 } else { 103 };
    let tmp = tempfile::tempdir().unwrap();
    let (Some(fits), Some(over)) = (
        dir_with_socket_len(tmp.path(), max),
        dir_with_socket_len(tmp.path(), max + 1),
    ) else {
        eprintln!("skipped: the temp dir {} is too long", tmp.path().display());
        return;
    };

    std::fs::create_dir(&fits).unwrap();
    let path = SocketPath::in_dir(&fits);
    assert_eq!(path.as_os_str().len(), max);
    path.check_len().unwrap();
    std::os::unix::net::UnixListener::bind(&path).expect("the longest path binds");

    std::fs::create_dir(&over).unwrap();
    let path = SocketPath::in_dir(&over);
    let err = path.check_len().unwrap_err().to_string();
    assert!(
        err.contains(&format!(
            "is {} bytes, more than the {max} a Unix socket allows",
            max + 1
        )),
        "{err}"
    );
    assert!(
        std::os::unix::net::UnixListener::bind(&path).is_err(),
        "binding agrees it is too long"
    );
}

#[cfg(unix)]
#[test]
fn the_server_binds_in_the_runtime_dir_when_the_state_dir_cannot_hold_the_socket() {
    use std::os::unix::fs::PermissionsExt;

    /// A bind that hands back where it bound, and fails anywhere under
    /// `refuse`, as a home without sockets (sshfs) does.
    fn binding(refuse: Option<&Path>) -> impl Fn(&SocketPath) -> std::io::Result<SocketPath> + '_ {
        move |path| match refuse {
            Some(dir) if path.starts_with(dir) => {
                Err(std::io::Error::other("Operation not supported"))
            }
            _ => Ok(path.clone()),
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let runtime = tmp.path().join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    let in_state = SocketPath::from(state.join("apollo.sock"));
    let in_runtime = SocketPath::from(runtime.join("apollo/apollo.sock"));
    let refused = |path: &Path| format!("binding {}: Operation not supported", path.display());

    // The state dir holds it.
    let bound = BoundSocket::bind_in(Ok(state.clone()), Some(&runtime), binding(None)).unwrap();
    assert_eq!((&bound.path, &bound.guard), (&in_state, &in_state));
    assert!(bound.fallback_reason.is_none());
    assert!(
        !runtime.join("apollo").exists(),
        "nothing made in the runtime dir"
    );

    // It can't: the runtime dir, in an owner-only directory.
    let bound =
        BoundSocket::bind_in(Ok(state.clone()), Some(&runtime), binding(Some(&state))).unwrap();
    assert_eq!((&bound.path, &bound.guard), (&in_runtime, &in_runtime));
    assert_eq!(
        format!("{:#}", bound.fallback_reason.unwrap()),
        refused(&in_state)
    );
    let mode = std::fs::metadata(runtime.join("apollo"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);

    // A state dir too long for a socket: the same.
    let long = tmp.path().join("d".repeat(120));
    let bound = BoundSocket::bind_in(Ok(long), Some(&runtime), binding(None)).unwrap();
    assert_eq!(bound.path, in_runtime);
    let reason = format!("{:#}", bound.fallback_reason.unwrap());
    assert!(reason.contains("more than the"), "{reason}");

    // No runtime dir (systemd, cron): the state dir's error.
    let err = BoundSocket::bind_in(Ok(state.clone()), None, binding(Some(&state))).unwrap_err();
    assert_eq!(format!("{err:#}"), refused(&in_state));

    // Neither holds it: both errors.
    let err = BoundSocket::bind_in(Ok(state.clone()), Some(&runtime), binding(Some(tmp.path())))
        .unwrap_err();
    assert_eq!(
        format!("{err:#}"),
        format!(
            "{}; and in the runtime directory: {}",
            refused(&in_state),
            refused(&in_runtime)
        )
    );
}

/// A status socket at `path` whose reports carry `pid`.
#[cfg(unix)]
fn serve_pid(path: &SocketPath, pid: u32) -> std::io::Result<SocketGuard> {
    let report = StatusReport { pid, ..sample() };
    Server::new(
        move || {
            let r = report.clone();
            async move { Ok(r) }
        },
        || async { Ok(outcome()) },
        |_| unreachable!("not asked"),
    )
    .serve(path)
}

/// The PID in the report from the socket at `path`.
#[cfg(unix)]
async fn pid_at(path: &SocketPath) -> anyhow::Result<u32> {
    let path = path.clone();
    tokio::task::spawn_blocking(move || Client::new(vec![path]).status())
        .await
        .unwrap()
        .map(|report| report.pid)
}

#[cfg(unix)]
#[tokio::test]
async fn a_second_server_on_a_live_socket_is_refused_and_the_first_keeps_answering() {
    let dir = tempfile::tempdir().unwrap();
    let path = SocketPath::from(dir.path().join("s.sock"));
    let first = serve_pid(&path, 1).unwrap();
    let err = serve_pid(&path, 2).err().unwrap();
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
    assert_eq!(
        err.to_string(),
        format!(
            "another apollo server answers on the status socket {}",
            path.display()
        )
    );
    assert_eq!(pid_at(&path).await.unwrap(), 1);
    drop(first);
    assert!(!path.exists(), "socket removed on shutdown");
}

#[cfg(unix)]
#[tokio::test]
async fn a_server_answering_in_the_state_dir_stops_a_second_from_binding_in_the_runtime_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let runtime = tmp.path().join("runtime");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir(&runtime).unwrap();
    let in_state = SocketPath::from(state.join("apollo.sock"));
    let first = serve_pid(&in_state, 1).unwrap();
    let err = BoundSocket::bind_in(Ok(state.clone()), Some(&runtime), |p| serve_pid(p, 2))
        .err()
        .unwrap();
    assert_eq!(
        format!("{err:#}"),
        format!(
            "binding {0}: another apollo server answers on the status socket {0}",
            in_state.display()
        )
    );
    assert!(
        !runtime.join("apollo").exists(),
        "nothing made in the runtime dir"
    );
    assert_eq!(pid_at(&in_state).await.unwrap(), 1);
    drop(first);
}

#[cfg(unix)]
#[test]
fn a_path_in_use_in_the_state_dir_is_not_a_reason_to_bind_in_the_runtime_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let runtime = tmp.path().join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    let in_use = |path: &SocketPath| -> std::io::Result<SocketPath> {
        if path.starts_with(tmp.path().join("state")) {
            Err(std::io::Error::from(std::io::ErrorKind::AddrInUse))
        } else {
            Ok(path.clone())
        }
    };
    let err = BoundSocket::bind_in(Ok(state.clone()), Some(&runtime), in_use).unwrap_err();
    assert!(
        format!("{err:#}").starts_with(&format!(
            "binding {}: ",
            state.join("apollo.sock").display()
        )),
        "{err:#}"
    );
    assert!(!runtime.join("apollo").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn answering_names_the_first_socket_a_server_answers_on_and_its_pid() {
    let dir = tempfile::tempdir().unwrap();
    let missing = SocketPath::from(dir.path().join("missing.sock"));
    let crashed = SocketPath::from(dir.path().join("crashed.sock"));
    drop(std::os::unix::net::UnixListener::bind(&crashed).unwrap());
    let live = SocketPath::from(dir.path().join("live.sock"));
    let _guard = serve_pid(&live, 9).unwrap();
    let paths = [missing.clone(), crashed.clone(), live.clone()];
    let found = tokio::task::spawn_blocking(move || Client::new(paths.into()).answering())
        .await
        .unwrap();
    assert_eq!(found, Some((live, Some(9))));
    let paths = [missing, crashed];
    let found = tokio::task::spawn_blocking(move || Client::new(paths.into()).answering())
        .await
        .unwrap();
    assert_eq!(found, None);
    assert_eq!(Client::new(vec![]).answering(), None);
}

#[cfg(unix)]
#[tokio::test]
async fn a_socket_left_by_a_server_that_crashed_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = SocketPath::from(dir.path().join("s.sock"));
    // Bound and closed: the file stays, nobody answers.
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    assert!(path.exists());
    let _guard = serve_pid(&path, 7).unwrap();
    assert_eq!(pid_at(&path).await.unwrap(), 7);
}

#[cfg(unix)]
#[tokio::test]
async fn a_plain_file_at_the_socket_path_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = SocketPath::from(dir.path().join("s.sock"));
    std::fs::write(&path, "left over").unwrap();
    let _guard = serve_pid(&path, 7).unwrap();
    assert_eq!(pid_at(&path).await.unwrap(), 7);
}

#[cfg(unix)]
#[tokio::test]
async fn stopping_leaves_the_socket_of_a_server_that_bound_the_path_since() {
    let dir = tempfile::tempdir().unwrap();
    let path = SocketPath::from(dir.path().join("s.sock"));
    let first = serve_pid(&path, 1).unwrap();
    // Someone removed it and another server bound the path.
    std::fs::remove_file(&path).unwrap();
    let second = serve_pid(&path, 2).unwrap();
    drop(first);
    assert_eq!(pid_at(&path).await.unwrap(), 2);
    drop(second);
    assert!(!path.exists(), "socket removed on shutdown");
}

#[cfg(unix)]
#[tokio::test]
async fn stopping_after_the_socket_was_removed_does_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = SocketPath::from(dir.path().join("s.sock"));
    let guard = serve_pid(&path, 1).unwrap();
    std::fs::remove_file(&path).unwrap();
    drop(guard);
    assert!(!path.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_client_finds_the_server_whichever_session_started_it() {
    async fn ask(paths: &[SocketPath]) -> anyhow::Result<u32> {
        let paths = paths.to_vec();
        tokio::task::spawn_blocking(move || Client::new(paths).status().map(|r| r.pid))
            .await
            .unwrap()
    }
    let state = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    let paths = SocketPath::candidates(state.path(), Some(runtime.path()));
    std::fs::create_dir(runtime.path().join("apollo")).unwrap();

    // Nothing answers: the error names the state dir's socket.
    let err = format!("{:#}", ask(&paths).await.unwrap_err());
    assert!(
        err.starts_with(&format!("connecting to {}: ", paths[0].display())),
        "{err}"
    );

    // Any other error stops there: a state dir that is a file (ENOTDIR,
    // which even root gets) isn't skipped for a server in the runtime dir.
    let file = state.path().join("file");
    std::fs::write(&file, "").unwrap();
    let blocked = [SocketPath::in_dir(&file), paths[1].clone()];
    let live = serve_pid(&paths[1], 2).unwrap();
    let err = format!("{:#}", ask(&blocked).await.unwrap_err());
    assert!(
        err.starts_with(&format!("connecting to {}: ", blocked[0].display())),
        "{err}"
    );
    drop(live);

    // A server bound in the state dir answers a client that has a runtime
    // dir, as when systemd started it and its user SSHes in.
    let guard = serve_pid(&paths[0], 1).unwrap();
    assert_eq!(ask(&paths).await.unwrap(), 1);
    drop(guard);

    // A server bound in the runtime dir (an older build, or a state dir
    // that can't hold a socket) still answers...
    let older = serve_pid(&paths[1], 2).unwrap();
    assert_eq!(ask(&paths).await.unwrap(), 2);
    // ...also past a socket that a crashed server left in the state dir.
    drop(std::os::unix::net::UnixListener::bind(&paths[0]).unwrap());
    assert!(paths[0].exists());
    assert_eq!(ask(&paths).await.unwrap(), 2);

    // The state dir is asked first.
    let guard = serve_pid(&paths[0], 1).unwrap();
    assert_eq!(ask(&paths).await.unwrap(), 1);
    drop((guard, older));

    // A state dir too long for a socket: the server binds in the runtime
    // dir, and the client finds it there past the long path.
    let long = state.path().join("d".repeat(120));
    let long_paths = SocketPath::candidates(&long, Some(runtime.path()));
    let bound = BoundSocket::bind_in(Ok(long), Some(runtime.path()), |p| serve_pid(p, 3)).unwrap();
    assert_eq!(bound.path, long_paths[1]);
    assert_eq!(ask(&long_paths).await.unwrap(), 3);
    drop(bound);
    let err = format!("{:#}", ask(&long_paths).await.unwrap_err());
    assert!(err.contains("a Unix socket allows"), "{err}");
}
