use std::time::{Duration, SystemTime};

use surrealdb::types::QueryError;

use apollo_domain::SystemTimeExt;

use crate::error::{Result, StorageError};
use crate::ext::SurrealErrorExt;

/// Run `op` until it isn't refused with a write conflict (instances doing the
/// same at the same moment), a little later each time; at most 8 more tries.
pub(super) async fn retry_conflicts<T, F, Fut>(mut op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, surrealdb::Error>>,
{
    let mut tries = 0u64;
    loop {
        match op().await {
            Ok(v) => return Ok(v),
            Err(e) if e.is_conflict() && tries < 8 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(20 * tries + jitter_ms())).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Run a transaction until it isn't refused with a write conflict, a little
/// later each time; at most 8 more tries, then [`StorageError::Contended`].
pub(super) async fn retry_contended<T, F, Fut>(mut op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, surrealdb::Error>>,
{
    let mut tries = 0u64;
    loop {
        match op().await {
            Ok(v) => return Ok(v),
            Err(e) if e.is_conflict() && tries < 8 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(20 * tries + jitter_ms())).await;
            }
            Err(e) if e.is_conflict() => return Err(StorageError::Contended(e.to_string())),
            Err(e) => return Err(e.into()),
        }
    }
}

/// A few milliseconds (0-19), so writers retrying in lockstep drift apart.
pub(super) fn jitter_ms() -> u64 {
    SystemTime::now().unix_nanos() % 20
}

/// The error that failed a transaction, from its statements' errors: a
/// write conflict if there was one (worth running again), else the first
/// statement that failed on its own, not one only skipped or cancelled
/// because of it.
pub(super) fn transaction_error(
    errors: std::collections::HashMap<usize, surrealdb::Error>,
) -> Option<surrealdb::Error> {
    let mut errors: Vec<(usize, surrealdb::Error)> = errors.into_iter().collect();
    errors.sort_by_key(|(i, _)| *i);
    let knock_on = |e: &surrealdb::Error| {
        matches!(
            e.query_details(),
            Some(QueryError::NotExecuted | QueryError::Cancelled)
        )
    };
    let pick = errors
        .iter()
        .position(|(_, e)| e.is_conflict())
        .or_else(|| errors.iter().position(|(_, e)| !knock_on(e)))
        .unwrap_or(0);
    (pick < errors.len()).then(|| errors.swap_remove(pick).1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A transaction's statement errors, as a SurrealDB 4.0 server reports
    /// them (statement 0 is `BEGIN`).
    fn errors(list: Vec<surrealdb::Error>) -> std::collections::HashMap<usize, surrealdb::Error> {
        list.into_iter()
            .enumerate()
            .map(|(i, e)| (i + 1, e))
            .collect()
    }

    fn not_executed() -> surrealdb::Error {
        surrealdb::Error::query(
            "The query was not executed due to a failed transaction".into(),
            QueryError::NotExecuted,
        )
    }

    #[test]
    fn a_conflicting_commit_is_retried() {
        let e = transaction_error(errors(vec![
            not_executed(),
            not_executed(),
            surrealdb::Error::query(
                "Cannot COMMIT: Transaction conflict: Write conflict, retry the transaction. \
                 This transaction can be retried"
                    .into(),
                QueryError::TransactionConflict,
            ),
        ]))
        .unwrap();
        assert!(e.is_conflict(), "{e}");
    }

    #[tokio::test]
    async fn an_error_marked_as_a_conflict_is_retried_whatever_its_text() {
        let mut tries = 0;
        let refused =
            || surrealdb::Error::query("try again".into(), QueryError::TransactionConflict);
        let res = retry_conflicts(|| {
            tries += 1;
            let first = tries == 1;
            async move { if first { Err(refused()) } else { Ok(()) } }
        })
        .await;
        assert!(res.is_ok(), "{res:?}");
        assert_eq!(tries, 2);
    }

    #[test]
    fn a_failing_statement_is_returned_not_retried() {
        let e = transaction_error(errors(vec![
            not_executed(),
            surrealdb::Error::validation(
                "Cannot perform addition with 'string' and 'int'".into(),
                None,
            ),
            surrealdb::Error::query(
                "The query was not executed due to a cancelled transaction".into(),
                QueryError::Cancelled,
            ),
            surrealdb::Error::query(
                "Cannot COMMIT: the transaction was aborted due to a prior error".into(),
                QueryError::NotExecuted,
            ),
        ]))
        .unwrap();
        assert!(!e.is_conflict(), "{e}");
        assert!(e.to_string().contains("Cannot perform addition"), "{e}");
        assert!(transaction_error(errors(Vec::new())).is_none());
    }
}
