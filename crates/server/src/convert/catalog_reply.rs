use apollo_engine::dto::catalog_entry::CatalogEntry;
use apollo_engine::dto::catalog_judge::CatalogJudge;
use apollo_proto as pb;

use super::catalog_judge::catalog_judge_to_proto;
use super::catalog_model::catalog_model_to_proto;

/// `Catalog.Get`, the models and judges in the order the engine lists them.
pub(crate) fn catalog_reply_to_proto(
    entries: Vec<CatalogEntry>, judges: Vec<CatalogJudge>,
) -> pb::CatalogReply {
    pb::CatalogReply {
        models: entries.into_iter().map(catalog_model_to_proto).collect(),
        judges: judges.into_iter().map(catalog_judge_to_proto).collect(),
    }
}
