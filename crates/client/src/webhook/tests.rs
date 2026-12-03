use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

use prost::Message;
use tokio::sync::{mpsc, oneshot};
use tonic::metadata::MetadataValue;
use tonic::{Request, Response, Status};

use apollo_proto::webhook_client::WebhookClient;
use apollo_proto::webhook_signature::{self, SIGNATURE_HEADER, TIMESTAMP_HEADER};
use apollo_proto::{Ack, TaskEvent};

use super::signature::{grpc_message, unix_now};
use super::{WebhookHandler, WebhookReceiver};

const SECRET: &str = "s3cret";

struct Recorder(mpsc::UnboundedSender<String>);

#[tonic::async_trait]
impl WebhookHandler for Recorder {
    async fn on_event(&self, event: TaskEvent) -> Result<Response<Ack>, Status> {
        let _ = self.0.send(event.task.unwrap_or_default().id);
        Ok(Response::new(Ack {}))
    }
}

fn task(id: &str) -> TaskEvent {
    TaskEvent {
        task: Some(apollo_proto::Task {
            id: id.into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Serve a receiver on a free port; returns a client to it, the handler's
/// channel, and a shutdown trigger.
async fn start(
    secret: Option<&str>,
) -> (
    WebhookClient<tonic::transport::Channel>,
    mpsc::UnboundedReceiver<String>,
    oneshot::Sender<()>,
) {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let (tx, rx) = mpsc::unbounded_channel();
    let (stop, stopped) = oneshot::channel::<()>();
    let mut receiver = WebhookReceiver::new(Recorder(tx));
    if let Some(s) = secret {
        receiver = receiver.secret(s);
    }
    tokio::spawn(receiver.serve_with_shutdown(addr, async {
        let _ = stopped.await;
    }));
    let url = format!("http://{addr}");
    for _ in 0..100 {
        if let Ok(client) = WebhookClient::connect(url.clone()).await {
            return (client, rx, stop);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("receiver did not start");
}

/// A request carrying `sent`, signed as if the payload were `signed_as` at
/// `timestamp`.
fn request(sent: &TaskEvent, signed_as: &TaskEvent, timestamp: i64) -> Request<TaskEvent> {
    let sig = webhook_signature::sign(SECRET.as_bytes(), timestamp, &signed_as.encode_to_vec());
    let mut req = Request::new(sent.clone());
    let md = req.metadata_mut();
    md.insert(
        TIMESTAMP_HEADER,
        MetadataValue::try_from(timestamp.to_string()).unwrap(),
    );
    md.insert(SIGNATURE_HEADER, MetadataValue::try_from(sig).unwrap());
    req
}

#[tokio::test]
async fn accepts_valid_and_rejects_forged_deliveries() {
    let (mut client, mut seen, stop) = start(Some(SECRET)).await;
    let now = unix_now();

    client
        .notify(request(&task("ok"), &task("ok"), now))
        .await
        .unwrap();
    assert_eq!(seen.recv().await.unwrap(), "ok");

    // A captured signature does not cover a different payload...
    let err = client
        .notify(request(&task("forged"), &task("ok"), now))
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::Unauthenticated);
    assert!(err.message().contains("invalid"), "{}", err.message());

    // ...nor can an old delivery be replayed.
    let old = now - 3600;
    let err = client
        .notify(request(&task("ok"), &task("ok"), old))
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::Unauthenticated);
    assert!(err.message().contains("window"), "{}", err.message());

    // Unsigned deliveries are refused.
    let err = client.notify(task("plain")).await.unwrap_err();
    assert_eq!(err.code(), tonic::Code::Unauthenticated);

    assert!(
        seen.try_recv().is_err(),
        "no forged delivery reached the handler"
    );
    let _ = stop.send(());
}

#[tokio::test]
async fn without_a_secret_everything_is_accepted() {
    let (mut client, mut seen, stop) = start(None).await;
    client.notify(task("plain")).await.unwrap();
    assert_eq!(seen.recv().await.unwrap(), "plain");
    let _ = stop.send(());
}

#[test]
fn grpc_frames_are_parsed_strictly() {
    assert_eq!(grpc_message(&[0, 0, 0, 0, 2, 7, 8]), Some(&[7u8, 8][..]));
    assert_eq!(grpc_message(&[0, 0, 0, 0, 0]), Some(&[][..]));
    assert_eq!(grpc_message(&[1, 0, 0, 0, 2, 7, 8]), None); // compressed
    assert_eq!(grpc_message(&[0, 0, 0, 0, 3, 7, 8]), None); // truncated
    assert_eq!(grpc_message(&[0, 0, 0, 0, 1, 7, 8]), None); // trailing bytes
    assert_eq!(grpc_message(&[0, 0]), None);
}
