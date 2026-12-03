mod access;
mod database;
mod delete;
mod rpc;
mod submit;
mod upload;

use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

use apollo_engine::Engine;
use apollo_proto::classify_chunk::Payload;
use apollo_proto::{ClassifyChunk, GetTaskRequest};
use tokio::sync::oneshot;

use crate::auth::AuthInterceptor;
use crate::serve::serve_with_shutdown;

fn get(id: &str) -> GetTaskRequest {
    GetTaskRequest {
        task_id: id.into(),
        view: 0,
    }
}

/// Serve `engine` on a free local port, unauthenticated: a client for it,
/// and the sender that stops it.
async fn served(
    engine: &Engine,
) -> (
    apollo_proto::inference_client::InferenceClient<tonic::transport::Channel>,
    oneshot::Sender<()>,
) {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(serve_with_shutdown(
        engine.clone(),
        addr,
        async {
            let _ = stopped.await;
        },
        AuthInterceptor::disabled(),
        None,
    ));
    let client = loop {
        match apollo_proto::inference_client::InferenceClient::connect(format!("http://{addr}"))
            .await
        {
            Ok(c) => break c,
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    };
    (client, stop)
}

/// A `ClassifyStream` of `data` (in 3-byte frames) for `nsfw`, with the
/// init `edit` makes.
fn stream_of(
    data: &[u8], edit: impl FnOnce(&mut apollo_proto::ClassifyStreamInit),
) -> impl futures::Stream<Item = ClassifyChunk> + Send + 'static {
    use apollo_proto::{ClassifyStreamInit, ModelList, classify_stream_init};
    let mut init = ClassifyStreamInit {
        kind: apollo_proto::MediaKind::Image as i32,
        run: Some(classify_stream_init::Run::Models(ModelList {
            names: vec!["nsfw".into()],
        })),
        ..Default::default()
    };
    edit(&mut init);
    let mut chunks = vec![ClassifyChunk {
        payload: Some(Payload::Init(init)),
    }];
    chunks.extend(data.chunks(3).map(|c| ClassifyChunk {
        payload: Some(Payload::Data(c.to_vec())),
    }));
    futures::stream::iter(chunks)
}

fn blake3_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}
