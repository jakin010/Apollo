use std::sync::Arc;

use apollo_config::{Backend, DatabaseConfig};

use crate::{SqliteStorage, Storage, StorageError, SurrealStorage};

/// Open the configured backend and run migrations. Returns a trait object so the
/// rest of the app stays backend-agnostic.
pub async fn open(db: &DatabaseConfig) -> Result<Arc<dyn Storage>, StorageError> {
    match db.backend {
        Backend::Sqlite => {
            let cfg = db.sqlite.clone().unwrap_or_default();
            let store = SqliteStorage::connect(&cfg).await?;
            store.migrate().await?;
            Ok(Arc::new(store))
        }
        Backend::Postgres => Err(StorageError::UnsupportedBackend("postgres".into())),
        Backend::Surrealdb => {
            let cfg = db.surrealdb.clone().ok_or_else(|| {
                StorageError::Surreal(
                    "backend is 'surrealdb' but [database.surrealdb] is missing".into(),
                )
            })?;
            // The migration has no limit: defining an index over existing rows
            // builds it first.
            let store = SurrealStorage::connect_within(&cfg, db.timeout).await?;
            store.migrate().await?;
            Ok(Arc::new(store))
        }
    }
}

/// The configured database when instances may share it (SurrealDB), for the
/// CLI's auth commands: connected within `[database].timeout`, with only the
/// auth tables defined (no full migration). `None` for SQLite, which opens no
/// file.
pub async fn connect_shared(db: &DatabaseConfig) -> Result<Option<Arc<dyn Storage>>, StorageError> {
    match db.backend {
        Backend::Sqlite => Ok(None),
        Backend::Postgres => Err(StorageError::UnsupportedBackend("postgres".into())),
        Backend::Surrealdb => {
            let cfg = db.surrealdb.clone().ok_or_else(|| {
                StorageError::Surreal(
                    "backend is 'surrealdb' but [database.surrealdb] is missing".into(),
                )
            })?;
            let store = SurrealStorage::connect_within(&cfg, db.timeout).await?;
            store.define_auth_tables().await?;
            Ok(Some(Arc::new(store)))
        }
    }
}
