use tokio::task::JoinHandle;

use crate::error::EngineError;

pub(crate) trait JoinHandleExt<T> {
    /// The task's result, a join failure (a panic or a cancel) read as
    /// [`EngineError::Join`].
    async fn joined(self) -> Result<T, EngineError>;
}

impl<T> JoinHandleExt<T> for JoinHandle<Result<T, EngineError>> {
    async fn joined(self) -> Result<T, EngineError> {
        self.await
            .unwrap_or_else(|e| Err(EngineError::Join(e.to_string())))
    }
}
