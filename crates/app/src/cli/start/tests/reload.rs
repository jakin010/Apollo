use std::time::Duration;

use apollo_engine::Lifecycle;
use apollo_proto::CreateListRequest;
use apollo_proto::blocklist_client::BlocklistClient;
use apollo_server::{AuthInterceptor, AuthSettings};
use pasetors::claims::Claims;
use tokio::net::TcpStream;
use tonic::Code;

use super::setup::{JUDGE, config_in, judging, model_in, reloader_in};
use crate::auth::Keypair;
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

#[tokio::test]
async fn a_reload_keeps_the_running_webhook_and_warns_of_one_the_next_start_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("apollo.toml");
    let model = model_in(&dir);
    let toml = |url: &str| {
        config_in(
            &dir,
            "port = 1\n",
            &format!("[webhook]\nurl = \"{url}\"\n{model}"),
        )
    };
    let reloader = reloader_in(&dir, &toml("http://127.0.0.1:1"), None).await;
    let running = || {
        reloader
            .engine
            .config()
            .webhook
            .as_ref()
            .map(|webhook| webhook.url.clone())
    };

    // `[webhook]` waits for a restart; a URL the next start can't use is
    // said now.
    std::fs::write(&file, toml("not a url")).unwrap();
    let outcome = reloader.reload().await.unwrap();
    assert_eq!(outcome.restart_required, ["webhook"]);
    assert!(
        outcome.warnings.len() == 1
            && outcome.warnings[0]
                .starts_with("the next start will fail: configuring webhook client"),
        "{:?}",
        outcome.warnings
    );
    assert_eq!(running().as_deref(), Some("http://127.0.0.1:1"));

    // One it can use: nothing to say.
    std::fs::write(&file, toml("http://127.0.0.1:2")).unwrap();
    let outcome = reloader.reload().await.unwrap();
    assert_eq!(outcome.restart_required, ["webhook"]);
    assert_eq!(outcome.warnings, Vec::<String>::new());
    assert_eq!(running().as_deref(), Some("http://127.0.0.1:1"));
}

#[tokio::test]
async fn a_reload_refuses_a_secret_file_the_next_start_cannot_use() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("apollo.toml");
    let model = model_in(&dir);
    for name in ["one", "two"] {
        std::fs::write(dir.path().join(name), name.repeat(16)).unwrap();
    }
    let path = |name: &str| dir.path().join(name).display().to_string();
    let toml = |name: &str| {
        let secret = path(name);
        let rest = format!("[privacy]\nsubject_key_secret_file = \"{secret}\"\n{model}");
        config_in(&dir, "port = 1\n", &rest)
    };
    let reloader = reloader_in(&dir, &toml("one"), None).await;
    let first = reloader.engine.config_generation().0;

    std::fs::write(&file, toml("gone")).unwrap();
    let error = format!("{:#}", reloader.reload().await.unwrap_err());
    let named = format!("privacy.subject_key_secret_file `{}`: ", path("gone"));
    assert!(error.contains(&named), "{error}");
    assert_eq!(reloader.engine.config_generation().0, first);

    std::fs::write(&file, toml("two")).unwrap();
    let outcome = reloader.reload().await.unwrap();
    assert_eq!(
        outcome.restart_required,
        ["privacy.subject_key_secret_file"]
    );
    let running = reloader.engine.config();
    assert_eq!(running.privacy.subject_key_secret_file, Some(path("one")));
}

#[tokio::test]
async fn a_reload_warns_of_a_subject_secret_the_next_start_will_miss() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("short"), "short").unwrap();
    std::fs::write(dir.path().join("good"), "1".repeat(32)).unwrap();
    let model = model_in(&dir);
    let app = "endpoint = \"127.0.0.1\"\nport = 1\n";
    let reloader = reloader_in(&dir, &config_in(&dir, app, &model), None).await;
    let names = |file: &str| {
        let path = dir.path().join(file);
        format!("privacy.subject_key_secret_file `{}`: ", path.display())
    };
    let judge = "judges.profiles";
    let file = "privacy.subject_key_secret_file";
    let unset = "judge `profiles` needs a subject secret: set `[privacy].subject_key_secret_file`";
    for (rest, secret, restart, problem) in [
        (JUDGE, None, vec![judge], Some(unset.to_string())),
        (JUDGE, Some("gone"), vec![file, judge], Some(names("gone"))),
        (
            JUDGE,
            Some("short"),
            vec![file, judge],
            Some(names("short")),
        ),
        (JUDGE, Some("good"), vec![file, judge], None),
        (&model, Some("gone"), vec![file], Some(names("gone"))),
        (&model, None, vec![], None),
    ] {
        judging(&dir, 1, rest, secret);
        let outcome = reloader.reload().await.unwrap();
        assert_eq!(outcome.restart_required, restart, "{secret:?}");
        let warnings = outcome.warnings;
        assert_eq!(
            warnings.len(),
            usize::from(problem.is_some()),
            "{warnings:?}"
        );
        if let Some(problem) = problem {
            let fails = format!("the next start will fail: {problem}");
            assert!(warnings[0].starts_with(&fails), "{warnings:?}");
        }
    }
}

/// `CreateList` of the list `known`, authorized by `token`.
async fn create_list(
    client: &mut BlocklistClient<tonic::transport::Channel>, token: &str,
) -> Result<(), Code> {
    let mut request = tonic::Request::new(CreateListRequest {
        list: "known".into(),
    });
    request
        .metadata_mut()
        .insert("authorization", token.parse().unwrap());
    client
        .create_list(request)
        .await
        .map(|_| ())
        .map_err(|s| s.code())
}

#[tokio::test]
async fn a_reload_swaps_the_auth_scopes_into_the_running_interceptor() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("apollo.toml");
    let toml = |blocklist: &str| {
        let rest = format!(
            "[models.hash]\narchitecture = \"pdq\"\nhash_source = \"database\"\n\
             list = \"known\"\ncategories = {{ 1 = \"known\" }}\n\
             [auth.scopes]\nadmin = [\"ops\"]\nblocklist = [{blocklist}]\n"
        );
        config_in(&dir, "port = 1\n", &rest)
    };
    let reloader = reloader_in(&dir, &toml(""), None).await;
    let keys = Keypair::generate().unwrap();
    let auth = AuthInterceptor::new(AuthSettings {
        public_key: keys.public.to_string(),
        scopes: reloader.scopes.clone(),
        revocation_file: None,
        shared_revocations: None,
    })
    .unwrap();
    let engine = reloader.engine.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let health = apollo_server::Health::new(engine.lifecycle()).await;
    let served = tokio::spawn(apollo_server::serve_on(
        engine.clone(),
        listener,
        health,
        auth,
        None,
    ));
    let mut claims = Claims::new().unwrap();
    claims.subject("lists").unwrap();
    let token = format!("Bearer {}", keys.secret.sign(&claims).unwrap());
    let mut client = BlocklistClient::connect(format!("http://{addr}"))
        .await
        .unwrap();
    assert_eq!(
        create_list(&mut client, &token).await,
        Err(Code::PermissionDenied)
    );

    // Added by a reload: the next call gets in, and the scopes aren't a
    // restart-only change.
    std::fs::write(&file, toml("\"lists\"")).unwrap();
    let outcome = reloader.reload().await.unwrap();
    assert_eq!(outcome.restart_required, Vec::<String>::new());
    assert_eq!(engine.config().auth.scopes.blocklist, ["lists"]);
    assert_eq!(create_list(&mut client, &token).await, Ok(()));

    // Removed by the next: refused again.
    std::fs::write(&file, toml("")).unwrap();
    let outcome = reloader.reload().await.unwrap();
    assert_eq!(outcome.restart_required, Vec::<String>::new());
    assert_eq!(
        create_list(&mut client, &token).await,
        Err(Code::PermissionDenied)
    );

    engine.lifecycle().stopping();
    tokio::time::timeout(Duration::from_secs(10), served)
        .await
        .expect("the server stops in time")
        .unwrap()
        .unwrap();
}
