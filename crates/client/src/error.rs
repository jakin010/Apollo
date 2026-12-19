/// Errors talking to an apollo server.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("transport error: {0}")]
    Transport(#[from] tonic::transport::Error),
    #[error("rpc error: {0}")]
    Status(#[from] tonic::Status),
    #[error("auth error: {0}")]
    Auth(String),
    #[error("invalid client configuration: {0}")]
    Config(String),
    #[error("`expected_size` is {expected} bytes, but the data is {actual} bytes")]
    ExpectedSize { expected: u64, actual: u64 },
}
