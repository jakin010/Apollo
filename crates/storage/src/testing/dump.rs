use std::collections::{BTreeMap, BTreeSet};

use sqlx::{Row as _, SqlitePool};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::types::Value;

/// A row's columns that hold something, each as text.
pub type DumpedRow = BTreeMap<String, String>;

/// Every row of every table the database lists, so also of one added later.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dump {
    pub tables: BTreeMap<String, Vec<DumpedRow>>,
}

impl Dump {
    /// The names of the tables a SQLite database lists, its own left out.
    pub async fn sqlite_tables(pool: &SqlitePool) -> BTreeSet<String> {
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        )
        .fetch_all(pool)
        .await
        .expect("listing the tables");
        names.into_iter().collect()
    }

    /// The names of the tables of the database `client` is on.
    pub async fn surreal_tables(client: &Surreal<Any>) -> BTreeSet<String> {
        let names: Vec<String> = client
            .query("RETURN object::keys((INFO FOR DB).tables)")
            .await
            .expect("listing the tables")
            .take(0)
            .expect("listing the tables");
        names.into_iter().collect()
    }

    pub async fn of_sqlite(pool: &SqlitePool) -> Self {
        let mut tables = BTreeMap::new();
        for table in Self::sqlite_tables(pool).await {
            let columns: Vec<String> =
                sqlx::query_scalar("SELECT name FROM pragma_table_info(?) ORDER BY cid")
                    .bind(&table)
                    .fetch_all(pool)
                    .await
                    .expect("listing a table's columns");
            let quoted: Vec<String> = columns.iter().map(|c| format!("quote({c})")).collect();
            let sql = format!("SELECT {} FROM {table} ORDER BY 1, 2", quoted.join(", "));
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .fetch_all(pool)
                .await
                .expect("reading a table");
            let rows = rows.iter().map(|row| {
                let held = columns.iter().enumerate().filter_map(|(index, column)| {
                    let text: String = row.get(index);
                    (text != "NULL").then(|| (column.clone(), text))
                });
                held.collect()
            });
            let rows = rows.collect();
            tables.insert(table, rows);
        }
        Self { tables }
    }

    pub async fn of_surreal(client: &Surreal<Any>) -> Self {
        let mut tables = BTreeMap::new();
        for table in Self::surreal_tables(client).await {
            let rows: Vec<BTreeMap<String, Value>> = client
                .query(format!("SELECT * FROM {table} ORDER BY id"))
                .await
                .expect("reading a table")
                .take(0)
                .expect("reading a table");
            let rows = rows.into_iter().map(|row| {
                let texts = row
                    .into_iter()
                    .map(|(field, value)| (field, format!("{value:?}")));
                texts.collect()
            });
            tables.insert(table, rows.collect());
        }
        Self { tables }
    }

    /// Whether `text`, of letters, digits and dashes, is in a row, also as
    /// the bytes of a blob.
    pub fn holds(&self, text: &str) -> bool {
        !self.rows_with(text).tables.is_empty()
    }

    /// The rows [`Dump::holds`] finds `text` in, without the other tables.
    #[must_use]
    pub fn rows_with(&self, text: &str) -> Self {
        // As SQLite's `quote` writes a blob.
        let blob: String = text.bytes().map(|byte| format!("{byte:02X}")).collect();
        let holds = |row: &DumpedRow| {
            let mut values = row.values();
            values.any(|value| value.contains(text) || value.contains(&blob))
        };
        let mut tables = self.tables.clone();
        for rows in tables.values_mut() {
            rows.retain(holds);
        }
        tables.retain(|_, rows| !rows.is_empty());
        Self { tables }
    }

    /// The columns of the task `id`'s row that hold something.
    pub fn task_columns(&self, id: &str) -> BTreeSet<String> {
        let of_task = |row: &&DumpedRow| {
            // SurrealDB's `id` is a record id; `key` holds the task's.
            let key = row.get("key").or_else(|| row.get("id"));
            key.is_some_and(|key| {
                key.contains(&format!("'{id}'")) || key.contains(&format!("\"{id}\""))
            })
        };
        let row = self.tables["tasks"].iter().find(of_task);
        row.expect("the task's row").keys().cloned().collect()
    }
}
