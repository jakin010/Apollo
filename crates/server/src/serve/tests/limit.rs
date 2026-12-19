use std::time::Duration;

use prost::Message;
use prost::bytes::{Buf, BufMut};
use tonic::Code;
use tonic::codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder};
use tonic::codegen::http::uri::PathAndQuery;
use tonic::transport::Channel;

use crate::testing::{Fixture, ends_within, fixture_with, serve_stoppable};

const MIB: usize = 1 << 20;

/// A request whose field 1 (`GetTaskRequest.task_id`,
/// `GetHashRequest.list`, `HealthCheckRequest.service`) is short, padded
/// with an unknown field the server skips, so the size is any we like and
/// no error repeats the padding.
#[derive(Clone, PartialEq, Message)]
struct Padded {
    #[prost(string, tag = "1")]
    first: String,
    #[prost(bytes = "vec", tag = "15")]
    padding: Vec<u8>,
}

impl Padded {
    /// One whose encoded size is exactly `size` bytes.
    fn sized(size: usize) -> Vec<u8> {
        let mut padded = Self {
            first: "missing".into(),
            padding: Vec::new(),
        };
        let mut padding = size.saturating_sub(20);
        loop {
            padded.padding = vec![0; padding];
            match padded.encoded_len() {
                len if len == size => return padded.encode_to_vec(),
                len if len < size => padding += size - len,
                _ => padding -= 1,
            }
        }
    }
}

/// Sends encoded bytes as they are and takes the answer's bytes back.
#[derive(Clone, Copy, Default)]
struct Raw;

impl Codec for Raw {
    type Encode = Vec<u8>;
    type Decode = Vec<u8>;
    type Encoder = Raw;
    type Decoder = Raw;

    fn encoder(&mut self) -> Raw {
        Raw
    }

    fn decoder(&mut self) -> Raw {
        Raw
    }
}

impl Encoder for Raw {
    type Item = Vec<u8>;
    type Error = tonic::Status;

    fn encode(&mut self, item: Vec<u8>, dst: &mut EncodeBuf<'_>) -> Result<(), tonic::Status> {
        dst.put_slice(&item);
        Ok(())
    }
}

impl Decoder for Raw {
    type Item = Vec<u8>;
    type Error = tonic::Status;

    fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<Vec<u8>>, tonic::Status> {
        Ok(Some(src.copy_to_bytes(src.remaining()).to_vec()))
    }
}

/// The status code `path` answers a request of `size` encoded bytes with.
async fn code(channel: &Channel, path: &'static str, size: usize) -> Code {
    let mut grpc = tonic::client::Grpc::new(channel.clone());
    grpc.ready().await.unwrap();
    let request = tonic::Request::new(Padded::sized(size));
    let status = grpc
        .unary(request, PathAndQuery::from_static(path), Raw)
        .await
        .unwrap_err();
    if status.code() == Code::OutOfRange {
        assert!(
            status.message().contains("message length too large"),
            "{status:?}"
        );
    }
    status.code()
}

/// Serve the real API for `f` and send `GetTask` and `GetHash` a request of
/// `size` encoded bytes each; returns their status codes.
async fn codes(f: &Fixture, size: usize) -> (Code, Code) {
    let (url, _addr, served) = serve_stoppable(&f.engine, Duration::from_secs(5)).await;
    let channel = Channel::from_shared(url).unwrap().connect().await.unwrap();
    let task = code(&channel, "/apollo.legacy.v1.Inference/GetTask", size).await;
    let hash = code(&channel, "/apollo.v1.Blocklist/GetHash", size).await;
    drop(channel);
    f.engine.lifecycle().stopping();
    ends_within(served, Duration::from_secs(10)).await;
    (task, hash)
}

/// What each service answers a request it takes: the task is unknown, and
/// the blocklist needs authentication, which these servers leave off.
const SERVED: (Code, Code) = (Code::NotFound, Code::PermissionDenied);
/// tonic's refusal of a request larger than the limit.
const REFUSED: (Code, Code) = (Code::OutOfRange, Code::OutOfRange);

#[test]
fn a_padded_request_has_the_size_asked() {
    for size in [1024, 1025, 4 * MIB, 4 * MIB + 1] {
        assert_eq!(Padded::sized(size).len(), size);
    }
}

#[tokio::test]
async fn a_request_at_the_limit_is_served() {
    let f = fixture_with("[limits]\nmax_request_bytes = \"1kb\"\n").await;
    assert_eq!(codes(&f, 1024).await, SERVED);
}

#[tokio::test]
async fn a_request_over_the_limit_is_refused() {
    let f = fixture_with("[limits]\nmax_request_bytes = \"1kb\"\n").await;
    assert_eq!(codes(&f, 1025).await, REFUSED);
}

#[tokio::test]
async fn without_the_key_a_request_of_4_mib_is_served() {
    let f = fixture_with("").await;
    assert_eq!(codes(&f, 4 * MIB).await, SERVED);
}

#[tokio::test]
async fn without_the_key_a_request_over_4_mib_is_refused() {
    let f = fixture_with("").await;
    assert_eq!(codes(&f, 4 * MIB + 1).await, REFUSED);
}

#[tokio::test]
async fn a_limit_of_zero_serves_a_request_over_4_mib() {
    let f = fixture_with("[limits]\nmax_request_bytes = \"0\"\n").await;
    assert_eq!(codes(&f, 4 * MIB + 1).await, SERVED);
}

#[tokio::test]
async fn a_limit_above_4_mib_serves_a_request_over_4_mib() {
    let config = "[limits]\nmax_request_bytes = \"5mb\"\n";
    assert_eq!(
        codes(&fixture_with(config).await, 4 * MIB + 1).await,
        SERVED
    );
    assert_eq!(
        codes(&fixture_with(config).await, 5 * MIB + 1).await,
        REFUSED
    );
}

#[tokio::test]
async fn the_health_service_refuses_a_request_over_the_limit_too() {
    let f = fixture_with("[limits]\nmax_request_bytes = \"1kb\"\n").await;
    let (url, _addr, served) = serve_stoppable(&f.engine, Duration::from_secs(5)).await;
    let channel = Channel::from_shared(url).unwrap().connect().await.unwrap();
    let check = "/grpc.health.v1.Health/Check";
    // `HealthCheckRequest.service` is field 1: an unknown name.
    assert_eq!(code(&channel, check, 1024).await, Code::NotFound);
    assert_eq!(code(&channel, check, 1025).await, Code::OutOfRange);
    drop(channel);
    f.engine.lifecycle().stopping();
    ends_within(served, Duration::from_secs(10)).await;
}
