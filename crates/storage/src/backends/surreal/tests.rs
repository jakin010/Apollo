use std::time::Duration;

use surrealdb::types::{Datetime, SurrealValue, Value};

use super::clean_up::{
    CANCELLED_WAITING, HELD_BY, LAPSED, OVERDUE_HELD, OVERDUE_WAITING, TIED_TO_GONE, WAITING_KINDS,
    WAITING_OF,
};
use super::counts::{
    COUNT_HELD_BY, COUNT_NEXT_LINE, POSITION, UNFINISHED_OF, UNFINISHED_UPLOADS, UPLOADS_OF,
    WAITING_OF_JUDGE,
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
        (HELD_BY, Value::None, "tasks_", "['processing']"),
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
                    .bind(("from", "main:"))
                    .bind(("to", "main;"))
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

/// For each query on `tasks` in `sql`, a statement that gives its plan: `sql` up
/// to there, so that the query sees the values it sees in `sql`. What an earlier
/// query finds is unknown to the planner in a block, and that costs the index.
fn plans_of(sql: &str) -> Vec<String> {
    let mut plans = Vec::new();
    for (start, _) in sql.match_indices("(SELECT") {
        let mut depth = 0;
        let mut read = sql[start..].split(|c| {
            depth += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            depth == 0
        });
        let read = read.next().unwrap_or_default();
        if !read.contains("FROM tasks") {
            continue;
        }
        let before = sql[..start].rfind(';').map_or("", |at| &sql[..=at]);
        let (before, after) = if sql.starts_with("BEGIN") {
            (before, "; COMMIT TRANSACTION")
        } else if before.is_empty() {
            ("", "")
        } else {
            (before, "; }")
        };
        plans.push(format!("{before} RETURN {read} EXPLAIN FULL){after}"));
    }
    plans
}

#[tokio::test]
async fn no_count_reads_a_finished_task_or_the_whole_line() {
    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    let line = "['queued', 'main', 'bulk'] MoreThanEqual";
    // The index and what each query of a block looks up there.
    let blocks = [
        (
            COUNT_NEXT_LINE,
            &[
                ("tasks_line", "['queued', 'any'] MoreThan 'bulk'"),
                ("tasks_line", "['queued'] MoreThan 'any'"),
                ("tasks_line", line),
                ("tasks_line", line),
            ][..],
        ),
        (
            UNFINISHED_OF,
            &[
                ("tasks_judge", "['spam', 'queued']"),
                ("tasks_judge", "['spam', 'processing']"),
            ],
        ),
        (WAITING_OF_JUDGE, &[("tasks_judge", "['spam', 'queued']")]),
        // Any index that starts with the state.
        (COUNT_HELD_BY, &[("tasks_", "['processing']")]),
        (POSITION, &[("tasks_line", line)]),
        (
            UPLOADS_OF,
            &[
                ("tasks_pin", "['queued', 'main-a']"),
                ("tasks_pin", "['processing', 'main-a']"),
            ],
        ),
        (
            UNFINISHED_UPLOADS,
            &[
                // Any index that starts with the state.
                ("tasks_", "['queued']"),
                ("tasks_", "['processing']"),
            ],
        ),
    ];
    scratch
        .remove_after(async {
            // The line that is looked for has to be there.
            scratch
                .client()
                .query(
                    "CREATE tasks:t1 SET key = 't1', kind = 'judge', state = 'queued',
                        place = 'main', class = 'bulk', queued_at = time::now()",
                )
                .await
                .unwrap()
                .check()
                .unwrap();
            for (sql, expected) in blocks {
                let plans = plans_of(sql);
                assert_eq!(plans.len(), expected.len(), "{sql}");
                for (read, (index, lookup)) in plans.iter().zip(expected) {
                    let mut response = scratch
                        .client()
                        .query(read)
                        .bind(("last_place", "any"))
                        .bind(("last_class", "bulk"))
                        .bind(("most", 101))
                        .bind(("judge", "spam"))
                        .bind(("from", "helper:gpu-1/"))
                        .bind(("to", "helper:gpu-10"))
                        .bind(("id", "t1"))
                        .bind(("name", "main-a"))
                        .await
                        .unwrap();
                    let value = response.num_statements().saturating_sub(2);
                    let plan: Value = response.take(value).unwrap();
                    let plan = format!("{plan:?}");
                    assert!(
                        plan.contains(index)
                            && plan.contains(lookup)
                            && !plan.contains("tasks_created")
                            && !plan.contains("sort_keys"),
                        "{index} {lookup}: {read}: {plan}"
                    );
                }
            }
        })
        .await;
}
