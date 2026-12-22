use apollo_engine::dto::catalog_entry::CatalogEntry;
use apollo_proto as pb;

use super::catalog_model::catalog_model_to_proto;

/// `Catalog.Get`, the models in the order the engine lists them.
pub(crate) fn catalog_reply_to_proto(entries: Vec<CatalogEntry>) -> pb::CatalogReply {
    pb::CatalogReply {
        models: entries.into_iter().map(catalog_model_to_proto).collect(),
        judges: Vec::new(),
    }
}
