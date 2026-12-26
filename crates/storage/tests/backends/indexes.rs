//! Which index each read of the line, of the clean-up and of today's claims
//! uses.

use super::{Raw, on_every_backend};

/// Reads on SQLite and on SurrealDB, each after what its plan has to say: the
/// index, and the columns or values looked up in it.
const PLANS: [([&str; 2], &str, [&str; 2], &str); 13] = [
    (
        ["idx_tasks_line ", "(place=? AND class=? AND (queued_at,id)>"],
        "SELECT id FROM tasks WHERE state = 'queued' AND place = 'any' AND class = 'bulk'
            AND cancel_requested = 0 AND deadline_at > 1 AND (queued_at, id) > (1, 'a')
         ORDER BY queued_at, id LIMIT 8",
        ["tasks_line", "['queued', 'any', 'bulk'] MoreThanEqual"],
        "SELECT key, queued_at FROM tasks WHERE state = 'queued' AND place = 'any' AND class = 'bulk'
            AND cancel_requested = false AND queued_at >= time::now() - 1h
            AND deadline_at > time::now()
         ORDER BY queued_at, key LIMIT 8",
    ),
    // What entered the line lately. Its place and class aren't looked up.
    (
        ["idx_tasks_lease ", "(state=? AND lease_until>"],
        "SELECT place, class, MIN(queued_at) FROM tasks INDEXED BY idx_tasks_lease
         WHERE state = 'queued' AND lease_until >= 1 AND queued_at < 9
            AND (lease_until <= 5 OR place NOT IN (SELECT value FROM json_each('[]')))
            AND cancel_requested = 0 AND deadline_at > 1 GROUP BY place, class",
        ["tasks_lease", "['queued'] MoreThanEqual"],
        "SELECT place, class, time::min(queued_at) AS oldest FROM tasks WITH INDEX tasks_lease
         WHERE state = 'queued' AND lease_until >= time::now() - 20s AND queued_at < time::now()
            AND (lease_until <= time::now() OR place NOT IN ['prefer:gpu'])
            AND cancel_requested = false AND deadline_at > time::now()
         GROUP BY place, class",
    ),
    // The check of tasks that were read goes by the id.
    (
        ["sqlite_autoindex_tasks_1 ", "(id=?)"],
        "SELECT id, changes FROM tasks
         WHERE id IN (SELECT value FROM json_each('[\"a\"]')) AND +state = 'queued'",
        ["Values", "[tasks:a]"],
        "SELECT key, changes FROM [tasks:a] WHERE state = 'queued'",
    ),
    (
        ["idx_tasks_deadline ", "(state=? AND deadline_at<"],
        "SELECT id FROM tasks WHERE state = 'queued' AND deadline_at <= 1",
        ["tasks_deadline", "['queued'] LessThanEqual"],
        "SELECT key FROM tasks WHERE state = 'queued' AND deadline_at <= time::now()",
    ),
    (
        ["idx_tasks_lease ", "(state=? AND lease_until<"],
        "SELECT id FROM tasks WHERE state = 'processing' AND lease_until < 1",
        ["tasks_lease", "['processing'] LessThan"],
        "SELECT key FROM tasks WHERE state = 'processing' AND lease_until < time::now()",
    ),
    (
        ["idx_tasks_cancel ", "(state=? AND cancel_requested="],
        "SELECT id FROM tasks WHERE state = 'queued' AND cancel_requested = 1",
        ["tasks_cancel", "['queued', true]"],
        "SELECT key FROM tasks WHERE state = 'queued' AND cancel_requested = true",
    ),
    (
        ["idx_tasks_pin ", "(state=? AND pin>"],
        "SELECT id FROM tasks WHERE state = 'queued' AND pin > ''",
        ["tasks_pin", "['queued'] MoreThan"],
        "SELECT key FROM tasks WHERE state = 'queued' AND pin > ''",
    ),
    (
        ["idx_tasks_judge ", "(judge=? AND state="],
        "SELECT COUNT(*) FROM tasks WHERE judge = 'spam' AND state = 'queued'",
        // `count()` of the same comes from an index the plan doesn't name.
        ["tasks_judge", "['spam', 'queued']"],
        "SELECT key FROM tasks WHERE judge = 'spam' AND state = 'queued'",
    ),
    // Today's reads by state alone: what a claim may take, the counts, the
    // purge and a list.
    (
        ["idx_tasks_", "(state=?)"],
        "SELECT id FROM tasks
         WHERE state IN ('queued', 'processing') AND (claim IS NULL OR lease_until < 1)
            AND (cancel_requested != 0 OR pin IS NULL OR pin = 'a' OR lease_until < 1)
         ORDER BY created_at, id LIMIT 8",
        ["tasks_", "['processing']"],
        "SELECT key, created_at FROM tasks
         WHERE state IN ['queued', 'processing']
            AND (claim = NONE OR (lease_until != NONE AND lease_until < time::now()))
            AND (cancel_requested = true OR pin = NONE OR pin = 'a'
                 OR (lease_until != NONE AND lease_until < time::now() - 1m))
         ORDER BY created_at, key LIMIT 8",
    ),
    (
        ["idx_tasks_", "(state=?)"],
        "SELECT id FROM tasks WHERE state IN ('queued', 'processing') AND claim IS NULL",
        ["tasks_", "['processing']"],
        "SELECT key FROM tasks WHERE state IN ['queued', 'processing'] AND claim = NONE",
    ),
    (
        ["idx_tasks_", "COVERING INDEX"],
        "SELECT state, COUNT(*) FROM tasks GROUP BY state",
        // Reads every task on SurrealDB, with `tasks_state` too.
        ["tasks_", ""],
        "",
    ),
    (
        ["idx_tasks_", "(state=?)"],
        "DELETE FROM tasks
         WHERE state IN ('completed', 'failed', 'cancelled', 'deleted') AND updated_at < 1",
        ["tasks_", "['deleted']"],
        "SELECT VALUE key FROM tasks
         WHERE state IN ['completed', 'failed', 'cancelled', 'deleted'] AND updated_at < 1 LIMIT 9",
    ),
    (
        ["idx_tasks_", "(state=?)"],
        "SELECT id FROM tasks WHERE state IN ('failed') ORDER BY created_at DESC, id DESC LIMIT 9",
        ["tasks_", "['failed']"],
        "SELECT key, created_at FROM tasks WHERE state IN ['failed']
         ORDER BY created_at DESC, key DESC LIMIT 9",
    ),
];

#[tokio::test]
async fn every_read_of_the_line_the_clean_up_and_todays_claims_uses_an_index() {
    on_every_backend(|backend| async move {
        for (sqlite_uses, sqlite, surreal_uses, surreal) in PLANS {
            let (uses, plan) = match &backend.raw {
                Raw::Sqlite { pool, .. } => {
                    let plan: Vec<(i64, i64, i64, String)> =
                        sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sqlite}")))
                            .fetch_all(pool)
                            .await
                            .unwrap();
                    let steps: Vec<String> = plan.into_iter().map(|step| step.3).collect();
                    (sqlite_uses, steps.join("\n"))
                }
                Raw::Surreal { .. } if surreal.is_empty() => continue,
                Raw::Surreal { client, .. } => {
                    let plan: surrealdb::types::Value = client
                        .query(format!("{surreal} EXPLAIN FULL"))
                        .await
                        .unwrap()
                        .take(0)
                        .unwrap();
                    (surreal_uses, format!("{plan:?}"))
                }
            };
            // Not the index of `created_at`, which every task is in.
            assert!(
                uses.iter().all(|part| plan.contains(part)) && !plan.contains("tasks_created"),
                "{}: {sqlite}: {plan}",
                backend.name
            );
        }
    })
    .await;
}
