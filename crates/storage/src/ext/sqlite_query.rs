use sqlx::Sqlite;
use sqlx::query::Query;
use sqlx::sqlite::SqliteArguments;

use crate::Delivery;

pub(crate) trait SqliteQueryExt {
    /// Bind a [`Delivery`]'s values, in order: delivered, target, holder,
    /// holder, ttl (ms).
    fn bind_delivery(self, delivery: Delivery<'_>) -> Self;
}

impl SqliteQueryExt for Query<'_, Sqlite, SqliteArguments> {
    fn bind_delivery(self, delivery: Delivery<'_>) -> Self {
        let (delivered, target, holder, ttl) = delivery.parts();
        self.bind(delivered)
            .bind(target.map(str::to_string))
            .bind(holder.map(str::to_string))
            .bind(holder.map(str::to_string))
            .bind(ttl.as_millis() as i64)
    }
}
