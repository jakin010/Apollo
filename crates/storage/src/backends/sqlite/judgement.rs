use std::collections::BTreeMap;

use async_trait::async_trait;

use apollo_domain::judgement::Judgement;

use super::SqliteStorage;
use crate::error::Result;
use crate::ext::JudgementExt;
use crate::store::JudgementStore;

#[async_trait]
impl JudgementStore for SqliteStorage {
    async fn judgement(&self, task_id: &str) -> Result<Option<Judgement>> {
        let json: Option<String> =
            sqlx::query_scalar("SELECT judgement_json FROM judgements WHERE task_id = ?")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?;
        json.map(|json| Judgement::from_stored(task_id, &json))
            .transpose()
    }

    async fn judgements(&self, task_ids: &[String]) -> Result<BTreeMap<String, Judgement>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT task_id, judgement_json FROM judgements
             WHERE task_id IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(task_ids)?)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(task_id, json)| {
                let judgement = Judgement::from_stored(&task_id, &json)?;
                Ok((task_id, judgement))
            })
            .collect()
    }
}
