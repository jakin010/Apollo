use apollo_proto::{CatalogReply, CatalogRequest};

use super::client::Client;
use crate::error::ClientError;

impl Client {
    /// The server's models: per model its name, architecture, modality,
    /// labels (or that they are still pending), repo, revision and device.
    pub async fn catalog(&self) -> Result<CatalogReply, ClientError> {
        let req = self.request(CatalogRequest {})?;
        Ok(self.catalog.clone().get(req).await?.into_inner())
    }
}
