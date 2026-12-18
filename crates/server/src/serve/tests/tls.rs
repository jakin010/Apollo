use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

use apollo_engine::Engine;
use apollo_proto::legacy::Task;
use tokio::sync::oneshot;

use crate::auth::AuthInterceptor;
use crate::serve::{TlsSettings, serve_with_shutdown};
use crate::testing::{fixture, fixture_with};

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

/// GetTask for an unknown id: `NOT_FOUND` proves the TLS session and the RPC
/// both worked. A rejected handshake surfaces as a connection error or (with
/// TLS 1.3, where the client certificate is checked after the client's side
/// of the handshake) as a status other than `NOT_FOUND`.
async fn probe(builder: apollo_client::ClientBuilder) -> Result<tonic::Code, String> {
    let client = builder.build().await.map_err(|e| e.to_string())?;
    match client.get_task("no-such-task").await {
        Err(apollo_client::ClientError::Status(s)) => Ok(s.code()),
        Err(e) => Err(e.to_string()),
        Ok(_) => Ok(tonic::Code::Ok),
    }
}

#[tokio::test]
async fn serves_tls() {
    let f = fixture().await;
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

    let trusted = apollo_client::Client::builder(&url).ca_certificate(pki.ca_pem.clone());
    assert_eq!(probe(trusted).await, Ok(tonic::Code::NotFound));
    // A client that does not trust the CA refuses the connection.
    assert!(probe(apollo_client::Client::builder(&url)).await.is_err());
    // Plaintext against a TLS port fails too.
    let plain = url.replace("https://", "http://");
    let outcome = probe(apollo_client::Client::builder(&plain)).await;
    assert_ne!(outcome, Ok(tonic::Code::NotFound));
    let _ = stop.send(());
}

#[tokio::test]
async fn mutual_tls_requires_a_client_certificate() {
    let f = fixture().await;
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

    let base = || apollo_client::Client::builder(&url).ca_certificate(pki.ca_pem.clone());
    let outcome = probe(base()).await;
    assert_ne!(outcome, Ok(tonic::Code::NotFound), "no client certificate");
    let with_cert = base().client_identity(pki.client.0.clone(), pki.client.1.clone());
    assert_eq!(probe(with_cert).await, Ok(tonic::Code::NotFound));
    // A certificate from a different CA is rejected.
    let stranger = make_pki();
    let wrong = base().client_identity(stranger.client.0, stranger.client.1);
    let outcome = probe(wrong).await;
    assert_ne!(
        outcome,
        Ok(tonic::Code::NotFound),
        "foreign client certificate"
    );
    let _ = stop.send(());
}

#[tokio::test]
async fn mutual_tls_holds_with_connection_age() {
    let f = fixture_with("[app]\nmax_connection_age_secs = 1\n").await;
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

    let base = || apollo_client::Client::builder(&url).ca_certificate(pki.ca_pem.clone());
    let outcome = probe(base()).await;
    assert_ne!(outcome, Ok(tonic::Code::NotFound), "no client certificate");
    let client = base()
        .client_identity(pki.client.0.clone(), pki.client.1.clone())
        .build()
        .await
        .unwrap();
    let unknown = |r: Result<Task, apollo_client::ClientError>| match r {
        Err(apollo_client::ClientError::Status(s)) => s.code(),
        other => panic!("expected a status, got {other:?}"),
    };
    assert_eq!(
        unknown(client.get_task("no-such-task").await),
        tonic::Code::NotFound
    );
    // Past the age, the client reconnects over TLS by itself.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        unknown(client.get_task("no-such-task").await),
        tonic::Code::NotFound
    );
    let _ = stop.send(());
}
