use surrealdb::engine::any::Any;
use surrealdb::method::Query;

use crate::Delivery;

pub(crate) trait SurrealQueryExt {
    /// Bind a [`Delivery`]'s values: `$delivered`, `$target`, `$holder`,
    /// `$ttl`.
    fn bind_delivery(self, delivery: Delivery<'_>) -> Self;
}

impl SurrealQueryExt for Query<'_, Any> {
    fn bind_delivery(self, delivery: Delivery<'_>) -> Self {
        let (delivered, target, holder, ttl) = delivery.parts();
        self.bind(("delivered", delivered))
            .bind(("target", target.map(str::to_string)))
            .bind(("holder", holder.map(str::to_string)))
            .bind(("ttl", ttl))
    }
}
