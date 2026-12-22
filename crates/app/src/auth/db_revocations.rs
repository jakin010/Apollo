use std::sync::Arc;

use apollo_domain::Revocation;
use apollo_storage::store::Storage;

/// The shared database's revocations, for the server to poll.
pub(crate) struct DbRevocations(pub(crate) Arc<dyn Storage>);

#[async_trait::async_trait]
impl apollo_server::RevocationSource for DbRevocations {
    async fn revocations(&self) -> Result<Vec<Revocation>, String> {
        self.0.revocations().await.map_err(|e| e.to_string())
    }
}
