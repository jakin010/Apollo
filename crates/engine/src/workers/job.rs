use std::sync::Arc;

use tokio::sync::oneshot;

use apollo_domain::DecodedImage;
use apollo_domain::cancel::CancelToken;

use super::InputShape;
use super::output::Output;
use crate::error::EngineError;

pub(super) type RunReply = oneshot::Sender<Result<Output, EngineError>>;
/// Answers a load request with the model's input shape.
pub(super) type LoadReply = oneshot::Sender<Result<InputShape, EngineError>>;

/// What a job runs on.
pub(super) enum Payload {
    /// Shared, so several models can classify one decoded image without
    /// copying it.
    Image(Arc<DecodedImage>),
    Text(Arc<str>),
}

/// A unit of work for a model worker, with the token of the run it belongs
/// to.
pub(super) enum Job {
    /// Run the model on one input (classify it, or read its text), merged
    /// with other pending inputs into a single batch.
    Run {
        input: Payload,
        cancel: CancelToken,
        reply: RunReply,
    },
    /// Make sure the weights are resident; replies with the model's input shape
    /// once they are (or the load error).
    Load {
        cancel: CancelToken,
        reply: LoadReply,
    },
}
