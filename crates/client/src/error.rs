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
    /// [`Client::judge_subject`](crate::Client::judge_subject) failed after it
    /// started the first media.
    #[error("judging the subject failed with {} media tasks made: {source}", .media_tasks.len())]
    JudgeSubject {
        source: Box<ClientError>,
        /// The ids of the media tasks the server made, in media order. No
        /// Judge task the client knows of refers to them.
        media_tasks: Vec<String>,
    },
}
