use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

use apollo_engine::lifecycle::Engine;
use apollo_proto::tasks_client::TasksClient;
use tokio::sync::oneshot;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Identity};

use crate::auth::AuthInterceptor;
use crate::serve::{TlsSettings, install_crypto_provider, serve_with_shutdown};
use crate::testing::{get_task, tasks_fixture};

struct Pki {
    ca_pem: String,
    server: (String, String),
    client: (String, String),
}

/// A throwaway CA with a server certificate for 127.0.0.1 and a client
/// certificate.
fn make_pki() -> Pki {
    use rcgen::{
        BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose,
        IsCa, KeyPair,
    };
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "apollo test CA");
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();

    let leaf = |names: Vec<String>, usage: ExtendedKeyUsagePurpose| {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(names).unwrap();
        params.extended_key_usages = vec![usage];
        let cert = params.signed_by(&key, &ca).unwrap();
        (cert.pem(), key.serialize_pem())
    };
    Pki {
        ca_pem: ca.pem(),
        server: leaf(
            vec!["127.0.0.1".into()],
            ExtendedKeyUsagePurpose::ServerAuth,
        ),
        client: leaf(vec!["client".into()], ExtendedKeyUsagePurpose::ClientAuth),
    }
}

/// Serve the real API with `tls` on a free port; returns its https URL and
/// a shutdown trigger.
async fn serve_tls(engine: Engine, tls: TlsSettings) -> (String, oneshot::Sender<()>) {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(serve_with_shutdown(
        engine,
        addr,
        async {
            let _ = stopped.await;
        },
        AuthInterceptor::disabled(),
        Some(tls),
    ));
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (format!("https://{addr}"), stop)
}

/// How a probe connects: the CA it trusts (none: plaintext) and its client
/// certificate.
#[derive(Clone, Default)]
struct Dial {
    ca_pem: Option<String>,
    identity: Option<(String, String)>,
}

impl Dial {
    fn trusting(ca_pem: &str) -> Self {
        Self {
            ca_pem: Some(ca_pem.to_string()),
            identity: None,
        }
    }

    fn with_identity(mut self, (cert, key): (String, String)) -> Self {
        self.identity = Some((cert, key));
        self
    }

    /// A `Tasks` client of `url`, over TLS when the url is `https`.
    async fn client(&self, url: &str) -> Result<TasksClient<Channel>, String> {
        install_crypto_provider();
        let mut endpoint = Channel::from_shared(url.to_string()).map_err(|e| e.to_string())?;
        if url.starts_with("https://") {
            let mut tls = ClientTlsConfig::new();
            if let Some(ca) = &self.ca_pem {
                tls = tls.ca_certificate(Certificate::from_pem(ca));
            }
            if let Some((cert, key)) = &self.identity {
                tls = tls.identity(Identity::from_pem(cert, key));
            }
            endpoint = endpoint.tls_config(tls).map_err(|e| e.to_string())?;
        }
        let channel = endpoint.connect().await.map_err(|e| e.to_string())?;
        Ok(TasksClient::new(channel))
    }
}

/// `Tasks.Get` for an unknown id: `NOT_FOUND` proves the TLS session and the
/// RPC both worked. A rejected handshake surfaces as a connection error or
/// (with TLS 1.3, where the client certificate is checked after the client's
/// side of the handshake) as a status other than `NOT_FOUND`.
async fn probe(url: &str, dial: &Dial) -> Result<tonic::Code, String> {
    let mut client = dial.client(url).await?;
    match get_task(&mut client, "no-such-task").await {
        Err(s) => Ok(s.code()),
        Ok(_) => Ok(tonic::Code::Ok),
    }
}

#[tokio::test]
async fn serves_tls() {
    let f = tasks_fixture("").await;
    let pki = make_pki();
    let (url, stop) = serve_tls(
        f.engine.clone(),
        TlsSettings {
            cert_pem: pki.server.0.clone().into(),
            key_pem: pki.server.1.clone().into(),
            client_ca_pem: None,
        },
    )
    .await;

    let trusted = Dial::trusting(&pki.ca_pem);
    assert_eq!(probe(&url, &trusted).await, Ok(tonic::Code::NotFound));
    // A client that does not trust the CA refuses the connection.
    let stranger = make_pki();
    let untrusted = Dial::trusting(&stranger.ca_pem);
    assert_ne!(
        probe(&url, &untrusted).await,
        Ok(tonic::Code::NotFound),
        "another CA"
    );
    // Plaintext against a TLS port fails too.
    let plain = url.replace("https://", "http://");
    let outcome = probe(&plain, &Dial::default()).await;
    assert_ne!(outcome, Ok(tonic::Code::NotFound));
    let _ = stop.send(());
    f.idle().await;
}

#[tokio::test]
async fn mutual_tls_requires_a_client_certificate() {
    let f = tasks_fixture("").await;
    let pki = make_pki();
    let (url, stop) = serve_tls(
        f.engine.clone(),
        TlsSettings {
            cert_pem: pki.server.0.clone().into(),
            key_pem: pki.server.1.clone().into(),
            client_ca_pem: Some(pki.ca_pem.clone().into()),
        },
    )
    .await;

    let base = Dial::trusting(&pki.ca_pem);
    let outcome = probe(&url, &base).await;
    assert_ne!(outcome, Ok(tonic::Code::NotFound), "no client certificate");
    let with_cert = base.clone().with_identity(pki.client.clone());
    assert_eq!(probe(&url, &with_cert).await, Ok(tonic::Code::NotFound));
    // A certificate from a different CA is rejected.
    let stranger = make_pki();
    let wrong = base.with_identity(stranger.client);
    let outcome = probe(&url, &wrong).await;
    assert_ne!(
        outcome,
        Ok(tonic::Code::NotFound),
        "foreign client certificate"
    );
    let _ = stop.send(());
    f.idle().await;
}

#[tokio::test]
async fn mutual_tls_holds_with_connection_age() {
    let f = tasks_fixture("[app]\nmax_connection_age_secs = 1\n").await;
    let pki = make_pki();
    let (url, stop) = serve_tls(
        f.engine.clone(),
        TlsSettings {
            cert_pem: pki.server.0.clone().into(),
            key_pem: pki.server.1.clone().into(),
            client_ca_pem: Some(pki.ca_pem.clone().into()),
        },
    )
    .await;

    let base = Dial::trusting(&pki.ca_pem);
    let outcome = probe(&url, &base).await;
    assert_ne!(outcome, Ok(tonic::Code::NotFound), "no client certificate");
    let mut client = base
        .with_identity(pki.client.clone())
        .client(&url)
        .await
        .unwrap();
    let unknown = |r: Result<apollo_proto::Task, tonic::Status>| match r {
        Err(s) => s.code(),
        other => panic!("expected a status, got {other:?}"),
    };
    assert_eq!(
        unknown(get_task(&mut client, "no-such-task").await),
        tonic::Code::NotFound
    );
    // Past the age, the client reconnects over TLS by itself.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        unknown(get_task(&mut client, "no-such-task").await),
        tonic::Code::NotFound
    );
    let _ = stop.send(());
    f.idle().await;
}
