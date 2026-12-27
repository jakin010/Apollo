use std::sync::Arc;

use apollo_config::{Backend, DatabaseConfig, SurrealdbConfig};

use super::Storage;
use crate::backends::{SqliteStorage, SurrealStorage};
use crate::error::{Result, StorageError};

/// Open the configured backend and run its migration. Returns a trait object
/// so the rest of the app stays backend-agnostic.
pub async fn open(db: &DatabaseConfig) -> Result<Arc<dyn Storage>> {
    open_as(db, None).await
}

/// [`open`] for the main `name`. A database of a lower form is updated only
/// while no other main runs on it
/// ([`StorageError::DatabaseInUse`]); without a name, every main is another.
pub async fn open_as(db: &DatabaseConfig, name: Option<&str>) -> Result<Arc<dyn Storage>> {
    match db.backend {
        Backend::Sqlite => {
            let cfg = db.sqlite.clone().unwrap_or_default();
            let store = SqliteStorage::connect(&cfg).await?;
            store.migrate_as(name).await?;
            Ok(Arc::new(store))
        }
        Backend::Postgres => Err(StorageError::UnsupportedBackend("postgres".into())),
        Backend::Surrealdb => {
            // The migration has no limit: defining an index over existing rows
            // builds it first.
            let store = SurrealStorage::connect_within(surreal_section(db)?, db.timeout).await?;
            store.migrate_as(name).await?;
            Ok(Arc::new(store))
        }
    }
}

/// The configured database when instances may share it (SurrealDB), for the
/// CLI's auth commands: connected within `[database].timeout`, with only the
/// auth tables defined (no full migration). `None` for SQLite, which opens no
/// file.
pub async fn connect_shared(db: &DatabaseConfig) -> Result<Option<Arc<dyn Storage>>> {
    match db.backend {
        Backend::Sqlite => Ok(None),
        Backend::Postgres => Err(StorageError::UnsupportedBackend("postgres".into())),
        Backend::Surrealdb => {
            let store = SurrealStorage::connect_within(surreal_section(db)?, db.timeout).await?;
            store.define_auth_tables().await?;
            Ok(Some(Arc::new(store)))
        }
    }
}

fn surreal_section(db: &DatabaseConfig) -> Result<&SurrealdbConfig> {
    db.surrealdb.as_ref().ok_or_else(|| {
        StorageError::Surreal("backend is 'surrealdb' but [database.surrealdb] is missing".into())
    })
}
