use std::collections::BTreeMap;

use async_trait::async_trait;

use apollo_domain::judgement::Judgement;

use super::SurrealStorage;
use super::dto::JudgementRow;
use crate::error::Result;
use crate::ext::JudgementExt;
use crate::store::JudgementStore;

#[async_trait]
impl JudgementStore for SurrealStorage {
    async fn judgement(&self, task_id: &str) -> Result<Option<Judgement>> {
        let json: Option<String> = self
            .db
            .query("SELECT VALUE judgement_json FROM ONLY type::record('judgements', $id)")
            .bind(("id", task_id.to_string()))
            .await?
            .take(0)?;
        json.map(|json| Judgement::from_stored(task_id, &json))
            .transpose()
    }

    async fn judgements(&self, task_ids: &[String]) -> Result<BTreeMap<String, Judgement>> {
        let rows: Vec<JudgementRow> = self
            .db
            .query(
                "SELECT task_id, judgement_json
                 FROM $ids.map(|$id| type::record('judgements', $id))",
            )
            .bind(("ids", task_ids.to_vec()))
            .await?
            .take(0)?;
        rows.into_iter()
            .map(|row| {
                let judgement = Judgement::from_stored(&row.task_id, &row.judgement_json)?;
                Ok((row.task_id, judgement))
            })
            .collect()
    }
}
