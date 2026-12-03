use std::time::Duration;

use apollo_domain::{BlockedHash, BlocklistChange, BlocklistWrite, ListHeader};

use super::SurrealStorage;
use super::conflict::{jitter_ms, transaction_error};
use super::dto::{AppliedRow, ChangeRow, EntryInsert, EntryRow, ListHeaderRow, RemovedRow};
use crate::error::{Result, StorageError};
use crate::ext::SurrealErrorExt;
use crate::{ChangeCursor, ListVersion, PageCursor};

/// Apply a blocklist write (`$adds`, `$removes`) to `$list` as `$actor`, in
/// one transaction: only the entries it changes are written, each stamped with
/// the list's next version, and the header's `count` moves by the entries
/// that became active or inactive. A write that changes nothing, or a list
/// that doesn't exist, writes nothing. The last statement (before the commit)
/// says what it did.
const BLOCKLIST_APPLY: &str = "
    BEGIN TRANSACTION;
    LET $head = (SELECT version, epoch FROM ONLY type::record('pdq_list', $list));
    LET $add = IF $head = NONE { [] } ELSE {
        $adds.filter(|$a| {
            LET $o = type::record('pdq_entry', [$list, $a.hash]).*;
            $o = NONE OR $o.removed != false
                OR $o.category != $a.category OR $o.reference != $a.reference
        })
    };
    LET $gained = array::len($add.filter(|$a|
        type::record('pdq_entry', [$list, $a.hash]).removed != false));
    LET $drop = IF $head = NONE { [] } ELSE {
        $removes.filter(|$h| type::record('pdq_entry', [$list, $h]).removed = false)
    };
    LET $changed = array::len($add) + array::len($drop);
    LET $v = IF $changed = 0 { $head.version } ELSE {
        (UPDATE type::record('pdq_list', $list) SET
            version += 1, count += $gained - array::len($drop) RETURN VALUE version)[0]
    };
    FOR $a IN $add {
        UPSERT type::record('pdq_entry', [$list, $a.hash]) SET
            list = $list, hash = $a.hash, category = $a.category, reference = $a.reference,
            removed = false, version = $v, updated_by = $actor, updated_at = time::now();
    };
    FOR $h IN $drop {
        UPDATE type::record('pdq_entry', [$list, $h]) SET
            removed = true, reference = NONE, version = $v, updated_by = $actor,
            updated_at = time::now();
    };
    RETURN { found: $head != NONE, version: $v ?? 0, epoch: $head.epoch ?? '', changed: $changed };
    COMMIT TRANSACTION;
";

/// A blocklist entry of the stored shape (rows written by hand may not be):
/// a lowercase PDQ hash, a `u32` category, an integer version, and the list
/// and hash of its record id.
macro_rules! pdq_entry_valid {
    () => {
        "list = record::id(id)[0] AND hash = record::id(id)[1]
            AND type::is_string(hash) AND string::len(hash) = 64 AND string::is_hexadecimal(hash)
            AND string::lowercase(hash) = hash
            AND type::is_int(category) AND category >= 0 AND category <= 4294967295
            AND type::is_int(version) AND type::is_bool(removed)
            AND (reference = NONE OR type::is_string(reference))"
    };
}

/// Remove every active entry of `$list` whose reference is `$reference`, as
/// `$actor`, in one transaction, as [`BLOCKLIST_APPLY`] removes: under the
/// list's next version, the header's `count` down by as many, nothing
/// written when none matches. Entries are found by the `(list, reference)`
/// index. The last statement (before the commit) says what it did, with the
/// hashes removed.
const BLOCKLIST_REMOVE_REFERENCE: &str = concat!(
    "
    BEGIN TRANSACTION;
    LET $head = (SELECT version, epoch FROM ONLY type::record('pdq_list', $list));
    LET $drop = IF $head = NONE { [] } ELSE {
        (SELECT VALUE hash FROM pdq_entry
         WHERE list = $list AND reference = $reference AND removed = false AND ",
    pdq_entry_valid!(),
    ")
    };
    LET $changed = array::len($drop);
    LET $v = IF $changed = 0 { $head.version } ELSE {
        (UPDATE type::record('pdq_list', $list) SET
            version += 1, count -= $changed RETURN VALUE version)[0]
    };
    FOR $h IN $drop {
        UPDATE type::record('pdq_entry', [$list, $h]) SET
            removed = true, reference = NONE, version = $v, updated_by = $actor,
            updated_at = time::now();
    };
    RETURN { found: $head != NONE, version: $v ?? 0, epoch: $head.epoch ?? '', hashes: $drop };
    COMMIT TRANSACTION;
"
);

impl SurrealStorage {
    pub(super) async fn surreal_blocklist_create(&self, list: &str) -> Result<ListHeader> {
        // CREATE on the one record id is the create-if-absent.
        let mut tries = 0;
        loop {
            let created = self
                .db
                .query(
                    "CREATE type::record('pdq_list', $list) CONTENT {
                        list: $list, version: 0, epoch: <string> rand::uuid::v4(), count: 0,
                        purged_version: 0, created_at: time::now()
                     } RETURN NONE",
                )
                .bind(("list", list.to_string()))
                .await
                .and_then(surrealdb::IndexedResults::check);
            // Created now; or before, by another ("already exists", or a
            // failed commit when the two overlapped); or ours went through
            // and its answer was lost: look.
            let err = created.err();
            if let Some(header) = self.surreal_blocklist_header(list).await? {
                return Ok(header);
            }
            let Some(e) = err else {
                return Err(StorageError::NoSuchList(list.to_string()));
            };
            tries += 1;
            if tries == 6 {
                return Err(e.into());
            }
            tokio::time::sleep(Duration::from_millis(20 * tries + jitter_ms())).await;
        }
    }

    pub(super) async fn surreal_blocklist_header(&self, list: &str) -> Result<Option<ListHeader>> {
        let mut resp = self
            .db
            .query(
                "SELECT version, epoch, count, purged_version
                 FROM ONLY type::record('pdq_list', $list)",
            )
            .bind(("list", list.to_string()))
            .await?;
        let row: Option<ListHeaderRow> = resp.take(0)?;
        Ok(row.map(ListHeader::from))
    }

    pub(super) async fn surreal_blocklist_apply(
        &self, list: &str, adds: &[BlockedHash], removes: &[String], actor: &str,
    ) -> Result<ListVersion> {
        let BlocklistWrite { adds, removes } = BlocklistWrite::new(adds, removes)?;
        let adds: Vec<EntryInsert> = adds
            .into_iter()
            .map(|a| EntryInsert {
                hash: a.hash,
                category: i64::from(a.category),
                reference: a.reference,
            })
            .collect();
        // Every write to a list bumps its header, so concurrent writers to
        // one list conflict and all but one are refused at the commit: try
        // again, a little later. Nothing else is retried: any other failure
        // happens again, and goes back as it is. (A write whose answer was
        // lost may have landed; the trait docs say what running it again
        // reports.)
        let mut tries = 0u64;
        let applied = loop {
            let attempt = async {
                let mut resp = self
                    .db
                    .query(BLOCKLIST_APPLY)
                    .bind(("list", list.to_string()))
                    .bind(("adds", adds.clone()))
                    .bind(("removes", removes.clone()))
                    .bind(("actor", actor.to_string()))
                    .await?;
                if let Some(e) = transaction_error(resp.take_errors()) {
                    return Err(e);
                }
                let last = resp.num_statements().saturating_sub(2);
                resp.take::<Option<AppliedRow>>(last)
            };
            match attempt.await {
                Ok(row) => break row,
                Err(e) if e.is_conflict() && tries < 8 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(20 * tries + jitter_ms())).await;
                }
                Err(e) if e.is_conflict() => return Err(StorageError::Contended(e.to_string())),
                Err(e) => return Err(e.into()),
            }
        };
        match applied {
            Some(r) if r.found => Ok(ListVersion {
                version: r.version as u64,
                epoch: r.epoch,
                changed: r.changed as u64,
            }),
            Some(_) => Err(StorageError::NoSuchList(list.to_string())),
            None => Err(StorageError::Corrupt(
                "a blocklist write returned nothing".into(),
            )),
        }
    }

    pub(super) async fn surreal_blocklist_remove_reference(
        &self, list: &str, reference: &str, actor: &str,
    ) -> Result<(ListVersion, Vec<String>)> {
        if reference.is_empty() {
            return Err(StorageError::Invalid("the reference is empty".into()));
        }
        // Retried on a write conflict, as `blocklist_apply` is.
        let mut tries = 0u64;
        let removed = loop {
            let attempt = async {
                let mut resp = self
                    .db
                    .query(BLOCKLIST_REMOVE_REFERENCE)
                    .bind(("list", list.to_string()))
                    .bind(("reference", reference.to_string()))
                    .bind(("actor", actor.to_string()))
                    .await?;
                if let Some(e) = transaction_error(resp.take_errors()) {
                    return Err(e);
                }
                let last = resp.num_statements().saturating_sub(2);
                resp.take::<Option<RemovedRow>>(last)
            };
            match attempt.await {
                Ok(row) => break row,
                Err(e) if e.is_conflict() && tries < 8 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(20 * tries + jitter_ms())).await;
                }
                Err(e) if e.is_conflict() => return Err(StorageError::Contended(e.to_string())),
                Err(e) => return Err(e.into()),
            }
        };
        match removed {
            Some(r) if r.found => {
                let mut hashes = r.hashes;
                hashes.sort();
                Ok((
                    ListVersion {
                        version: r.version as u64,
                        epoch: r.epoch,
                        changed: hashes.len() as u64,
                    },
                    hashes,
                ))
            }
            Some(_) => Err(StorageError::NoSuchList(list.to_string())),
            None => Err(StorageError::Corrupt(
                "a blocklist removal returned nothing".into(),
            )),
        }
    }

    pub(super) async fn surreal_blocklist_changes(
        &self, list: &str, after: (u64, &str), limit: usize,
    ) -> Result<Vec<BlocklistChange>> {
        let Some(cursor) = ChangeCursor::new(after, limit) else {
            return Ok(Vec::new());
        };
        // Two ranges of the (list, version, hash) index, each read in index
        // order and only as far as the limit: the rest of version `v`, then
        // what came after. (One `version > $v OR ...` predicate isn't a
        // range: it reads and sorts every entry of the list.)
        let mut resp = self
            .db
            .query(concat!(
                "SELECT hash, category, reference, removed, version FROM pdq_entry
                 WHERE list = $list AND version = $v AND hash > $h AND ",
                pdq_entry_valid!(),
                " ORDER BY version, hash LIMIT $limit;
                 SELECT hash, category, reference, removed, version FROM pdq_entry
                 WHERE list = $list AND version > $v AND ",
                pdq_entry_valid!(),
                " ORDER BY version, hash LIMIT $limit;"
            ))
            .bind(("list", list.to_string()))
            .bind(("v", cursor.version))
            .bind(("h", cursor.hash))
            .bind(("limit", cursor.limit))
            .await?;
        let mut rows: Vec<ChangeRow> = resp.take(0)?;
        rows.extend(resp.take::<Vec<ChangeRow>>(1)?);
        Ok(rows
            .into_iter()
            .take(cursor.limit as usize)
            .map(|r| BlocklistChange {
                entry: BlockedHash {
                    hash: r.hash,
                    category: r.category as u32,
                    reference: r.reference,
                },
                removed: r.removed,
                version: r.version as u64,
            })
            .collect())
    }

    pub(super) async fn surreal_blocklist_page(
        &self, list: &str, after_hash: Option<&str>, limit: usize,
    ) -> Result<Vec<BlockedHash>> {
        let cursor = PageCursor::new(after_hash, limit);
        // A range of record ids reads in id order, and only as far as the
        // limit (an ORDER BY would read the whole list first). Strings sort
        // before objects, so `[$list, {}]` is past every hash. A row whose
        // fields don't match its id (written by hand) is left out, so the
        // hash returned is always the key the next page starts after.
        let mut resp = self
            .db
            .query(concat!(
                "SELECT hash, category, reference FROM pdq_entry:[$list, $after]>..[$list, {}]
                 WHERE removed = false AND ",
                pdq_entry_valid!(),
                " LIMIT $limit"
            ))
            .bind(("list", list.to_string()))
            .bind(("after", cursor.after))
            .bind(("limit", cursor.limit))
            .await?;
        let rows: Vec<EntryRow> = resp.take(0)?;
        Ok(rows
            .into_iter()
            .map(|r| BlockedHash {
                hash: r.hash,
                category: r.category as u32,
                reference: r.reference,
            })
            .collect())
    }

    pub(super) async fn surreal_blocklist_get(
        &self, list: &str, hash: &str,
    ) -> Result<Option<BlockedHash>> {
        // The one record by its id; a row whose fields don't match its id
        // (written by hand) reads as none, as in a page.
        let mut resp = self
            .db
            .query(concat!(
                "SELECT hash, category, reference FROM type::record('pdq_entry', [$list, $hash])
                 WHERE removed = false AND ",
                pdq_entry_valid!()
            ))
            .bind(("list", list.to_string()))
            .bind(("hash", hash.to_ascii_lowercase()))
            .await?;
        let rows: Vec<EntryRow> = resp.take(0)?;
        Ok(rows.into_iter().next().map(|r| BlockedHash {
            hash: r.hash,
            category: r.category as u32,
            reference: r.reference,
        }))
    }
}
