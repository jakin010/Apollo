use std::time::Duration;

use surrealdb::types::{Datetime, SurrealValue, Value};

use super::clean_up::{
    CANCELLED_WAITING, HELD_BY_MAINS, LAPSED, OVERDUE_HELD, OVERDUE_WAITING, TIED_TO_GONE,
    WAITING_KINDS, WAITING_OF,
};
use crate::testing::SurrealScratch;

#[tokio::test]
async fn no_read_of_the_clean_up_scans_the_tasks() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    let grace = Duration::from_secs(30).into_value();
    let alive = vec!["main-a".to_string()].into_value();
    let revision = "rev-1".to_string().into_value();
    // Each read with its `$given`, its index and what it looks up there.
    let reads = [
        (
            LAPSED,
            Value::None,
            "tasks_lease",
            "['processing'] LessThan",
        ),
        (
            OVERDUE_WAITING,
            Value::None,
            "tasks_deadline",
            "['queued'] LessThanEqual",
        ),
        (
            OVERDUE_HELD,
            grace,
            "tasks_deadline",
            "['processing'] LessThan",
        ),
        (
            CANCELLED_WAITING,
            Value::None,
            "tasks_cancel",
            "['queued', true]",
        ),
        (TIED_TO_GONE, alive, "tasks_pin", "['queued'] MoreThanEqual"),
        // Any index that starts with the state.
        (WAITING_OF, revision, "tasks_", "['queued']"),
        (WAITING_KINDS, Value::None, "tasks_", "['queued']"),
        (HELD_BY_MAINS, Value::None, "tasks_", "['processing']"),
    ];
    scratch
        .remove_after(async {
            for (sql, given, index, lookup) in reads {
                let plan: Value = scratch
                    .client()
                    .query(format!("{sql} EXPLAIN FULL"))
                    .bind(("given", given))
                    .bind(("after_at", Datetime::now()))
                    .bind(("after_id", "a"))
                    .bind(("limit", 64))
                    .await
                    .unwrap()
                    .take(0)
                    .unwrap();
                let plan = format!("{plan:?}");
                assert!(
                    plan.contains(index)
                        && plan.contains(lookup)
                        && !plan.contains("tasks_created"),
                    "{index} {lookup}: {sql}: {plan}"
                );
            }
        })
        .await;
}
