//! PDQ blocklists.

use std::time::{Duration, Instant};

use apollo_domain::{BlockedHash, BlocklistChange};
use apollo_storage::backends::{SqliteStorage, SurrealStorage};
use apollo_storage::store::Storage;
use apollo_storage::testing::store::{SqliteScratch, SurrealScratch};
use apollo_storage::{ListVersion, StorageError};

use super::{Backend, Raw, on_every_backend};

/// A PDQ hash of 64 `c`s.
fn pdq(c: char) -> String {
    c.to_string().repeat(64)
}

fn blocked(c: char, category: u32, reference: Option<&str>) -> BlockedHash {
    BlockedHash {
        hash: pdq(c),
        category,
        reference: reference.map(str::to_string),
    }
}

/// Every change of `list` after `after`, read `page` at a time.
async fn all_changes(
    store: &dyn Storage, list: &str, after: (u64, &str), page: usize,
) -> Vec<BlocklistChange> {
    let mut out: Vec<BlocklistChange> = Vec::new();
    let mut cursor = (after.0, after.1.to_string());
    loop {
        let rows = store
            .blocklist_changes(list, (cursor.0, &cursor.1), page)
            .await
            .unwrap();
        let Some(last) = rows.last() else {
            return out;
        };
        assert!(rows.len() <= page);
        cursor = (last.version, last.entry.hash.clone());
        out.extend(rows);
    }
}

/// Every active entry of `list`, read `page` at a time.
async fn all_entries(store: &dyn Storage, list: &str, page: usize) -> Vec<BlockedHash> {
    let mut out: Vec<BlockedHash> = Vec::new();
    loop {
        let after = out.last().map(|e| e.hash.clone());
        let rows = store
            .blocklist_page(list, after.as_deref(), page)
            .await
            .unwrap();
        if rows.is_empty() {
            return out;
        }
        assert!(rows.len() <= page);
        out.extend(rows);
    }
}

/// Shared PDQ blocklists. `other` is a second connection to the same
/// database.
async fn exercise_blocklist(store: &dyn Storage, other: &dyn Storage) {
    // A list that was never created is missing, not empty, and can't be
    // written to.
    assert_eq!(store.blocklist_header("bl").await.unwrap(), None);
    let refused = store
        .blocklist_apply("bl", &[blocked('a', 1, None)], &[], "admin")
        .await;
    assert!(
        matches!(refused, Err(StorageError::NoSuchList(ref l)) if l == "bl"),
        "{refused:?}"
    );
    assert_eq!(store.blocklist_header("bl").await.unwrap(), None);
    assert!(
        store
            .blocklist_page("bl", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(all_changes(store, "bl", (0, ""), 10).await.is_empty());
    assert_eq!(store.blocklist_get("bl", &pdq('a')).await.unwrap(), None);

    // Creating: version 0, no entries; again (from anywhere) is the same list.
    let created = store.blocklist_create("bl").await.unwrap();
    assert_eq!(
        (created.version, created.count, created.purged_version),
        (0, 0, 0)
    );
    assert!(!created.epoch.is_empty());
    assert_eq!(other.blocklist_create("bl").await.unwrap(), created);
    assert_eq!(
        store.blocklist_header("bl").await.unwrap(),
        Some(created.clone())
    );
    let second = store.blocklist_create("bl2").await.unwrap();
    assert_ne!(second.epoch, created.epoch, "each list gets its own epoch");
    // Two creates of one list at once (from two connections) agree on it.
    let (x, y) = tokio::join!(store.blocklist_create("bl3"), other.blocklist_create("bl3"));
    let x = x.unwrap();
    assert_eq!(y.unwrap(), x);
    assert_eq!(
        store.blocklist_header("bl3").await.unwrap(),
        Some(x.clone())
    );
    assert_ne!(x.epoch, created.epoch);

    let apply = |adds: Vec<BlockedHash>, removes: Vec<String>| async move {
        store
            .blocklist_apply("bl", &adds, &removes, "admin")
            .await
            .unwrap()
    };
    let header = || async { store.blocklist_header("bl").await.unwrap().unwrap() };
    // Every write answers with the epoch of the list it went to.
    let changed = |version, changed| ListVersion {
        version,
        epoch: created.epoch.clone(),
        changed,
    };

    // Adding.
    let a = blocked('a', 1, None);
    let b = blocked('b', 2, Some("case-1"));
    assert_eq!(
        apply(vec![a.clone(), b.clone()], vec![]).await,
        changed(1, 2)
    );
    let h = header().await;
    assert_eq!(
        (h.version, h.count, h.epoch.as_str()),
        (1, 2, created.epoch.as_str())
    );

    // A write where every entry already is as asked changes nothing, not
    // even the version: adding what's there, removing what isn't.
    assert_eq!(
        apply(vec![a.clone(), b.clone()], vec![]).await,
        changed(1, 0)
    );
    assert_eq!(apply(vec![], vec![pdq('c')]).await, changed(1, 0));
    assert_eq!((header().await.version, header().await.count), (1, 2));

    // Changing a category (or reference) is a change; the count stays.
    let b3 = blocked('b', 3, Some("case-1"));
    assert_eq!(apply(vec![b3.clone()], vec![]).await, changed(2, 1));
    let b3r = blocked('b', 3, Some("case-2"));
    assert_eq!(apply(vec![b3r.clone()], vec![]).await, changed(3, 1));
    assert_eq!(header().await.count, 2);

    // Removing, again (a no-op), and adding back: the count follows the
    // entries that flipped.
    assert_eq!(apply(vec![], vec![pdq('b')]).await, changed(4, 1));
    assert_eq!(header().await.count, 1);
    assert_eq!(apply(vec![], vec![pdq('b')]).await, changed(4, 0));
    assert_eq!(all_entries(store, "bl", 10).await, std::slice::from_ref(&a));
    assert_eq!(apply(vec![b3r.clone()], vec![]).await, changed(5, 1));
    assert_eq!(header().await.count, 2);
    // An add and a remove in one write, under one version.
    let c = blocked('c', 1, None);
    assert_eq!(apply(vec![c.clone()], vec![pdq('a')]).await, changed(6, 2));
    assert_eq!(header().await.count, 2);
    assert_eq!(all_entries(store, "bl", 10).await, [b3r.clone(), c.clone()]);

    // One entry by its hash, in any case: an active one of this list only,
    // with its category and reference.
    let get = |list: &'static str, hash: String| async move {
        store.blocklist_get(list, &hash).await.unwrap()
    };
    assert_eq!(get("bl", pdq('b')).await, Some(b3r.clone()));
    assert_eq!(get("bl", pdq('c').to_uppercase()).await, Some(c.clone()));
    assert_eq!(get("bl", pdq('a')).await, None, "removed");
    assert_eq!(get("bl", pdq('d')).await, None, "never added");
    assert_eq!(get("bl2", pdq('b')).await, None, "another list's");
    assert_eq!(get("nope", pdq('b')).await, None, "no such list");
    assert_eq!(get("bl", "abc".into()).await, None, "not a hash");
    assert_eq!(
        other.blocklist_get("bl", &pdq('b')).await.unwrap(),
        Some(b3r.clone())
    );

    // Hashes are keys whatever their case: uppercase finds the lowercase
    // entry.
    let upper = BlockedHash {
        hash: pdq('c').to_uppercase(),
        ..c.clone()
    };
    assert_eq!(apply(vec![upper], vec![]).await, changed(6, 0));
    assert_eq!(
        apply(vec![], vec![pdq('b').to_uppercase()]).await,
        changed(7, 1)
    );
    assert_eq!(all_entries(store, "bl", 10).await, std::slice::from_ref(&c));
    let e = BlockedHash {
        hash: pdq('e').to_uppercase(),
        ..blocked('e', 1, None)
    };
    assert_eq!(apply(vec![e], vec![]).await, changed(8, 1));
    assert_eq!(
        all_entries(store, "bl", 10).await,
        [c.clone(), blocked('e', 1, None)],
        "stored lowercase"
    );

    // A hash listed twice (in any case), or not a hash, is refused, and
    // nothing is written.
    // The error names the entry by its place, never by its hash.
    for (adds, removes, at) in [
        (
            vec![blocked('d', 1, None)],
            vec![pdq('d').to_uppercase()],
            "removes[0]",
        ),
        (
            vec![blocked('d', 1, None), blocked('d', 2, None)],
            vec![],
            "adds[1]",
        ),
        (
            vec![blocked('d', 1, None)],
            vec!["abc".to_string()],
            "removes[0]",
        ),
        (vec![blocked('g', 1, None)], vec![], "adds[0]"),
    ] {
        let refused = store.blocklist_apply("bl", &adds, &removes, "admin").await;
        let Err(StorageError::Invalid(why)) = refused else {
            panic!("{refused:?}");
        };
        assert!(why.starts_with(at), "{why}");
        assert!(!why.contains(&pdq('d')) && !why.contains("abc"), "{why}");
    }
    assert_eq!(header().await.version, 8);

    // Changes, removals included, in (version, hash) order, read across a
    // version that wrote several entries (not in hash order), a page at a
    // time.
    assert_eq!(
        apply(
            vec![
                blocked('3', 1, None),
                blocked('1', 1, None),
                blocked('2', 1, None)
            ],
            vec![]
        )
        .await,
        changed(9, 3)
    );
    assert_eq!(
        apply(vec![blocked('0', 2, None)], vec![]).await,
        changed(10, 1)
    );
    let all = all_changes(store, "bl", (0, ""), 100).await;
    let seen: Vec<(u64, String, bool)> = all
        .iter()
        .map(|c| (c.version, c.entry.hash.clone(), c.removed))
        .collect();
    assert_eq!(
        seen,
        [
            (6, pdq('a'), true),
            (6, pdq('c'), false),
            (7, pdq('b'), true),
            (8, pdq('e'), false),
            (9, pdq('1'), false),
            (9, pdq('2'), false),
            (9, pdq('3'), false),
            (10, pdq('0'), false),
        ]
    );
    assert_eq!(all[1].entry, c, "a change carries the entry");
    assert_eq!(all[2].entry.category, 3, "a tombstone keeps its category");
    assert_eq!(all[2].entry.reference, None, "but not its reference");
    for page in [1, 2, 3] {
        assert_eq!(all_changes(store, "bl", (0, ""), page).await, all);
    }
    // From inside version 9: the rest of it, then what came after.
    let rest = all_changes(store, "bl", (9, &pdq('1')), 1).await;
    assert_eq!(rest, all[5..]);
    // A cursor's hash in any case; past the end, even past any version that
    // can be stored; any limit.
    assert_eq!(
        all_changes(store, "bl", (9, &pdq('1').to_uppercase()), 2).await,
        all[5..]
    );
    assert!(
        all_changes(store, "bl", (10, &pdq('0')), 5)
            .await
            .is_empty()
    );
    for v in [11, i64::MAX as u64, u64::MAX] {
        assert!(all_changes(store, "bl", (v, ""), 5).await.is_empty());
    }
    assert_eq!(
        store
            .blocklist_changes("bl", (0, ""), usize::MAX)
            .await
            .unwrap(),
        all
    );
    // Pages of active entries, in hash order.
    let entries = all_entries(store, "bl", 2).await;
    let hashes: Vec<&str> = entries.iter().map(|e| e.hash.as_str()).collect();
    assert_eq!(
        hashes,
        [pdq('0'), pdq('1'), pdq('2'), pdq('3'), pdq('c'), pdq('e')]
    );
    assert_eq!(
        store
            .blocklist_page("bl", Some(&pdq('2')), 2)
            .await
            .unwrap(),
        [blocked('3', 1, None), c.clone()]
    );
    assert_eq!(
        store
            .blocklist_page("bl", Some(&pdq('c').to_uppercase()), usize::MAX)
            .await
            .unwrap(),
        [blocked('e', 1, None)]
    );
    assert_eq!(header().await.count, 6);
    // Another list's entries are its own.
    assert!(
        store
            .blocklist_page("bl2", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(all_changes(store, "bl2", (0, ""), 10).await.is_empty());

    // Writers on two connections, all at once: each write gets its own
    // version, one after another, and none is lost.
    let base = header().await.version;
    let writers: Vec<(&dyn Storage, Vec<BlockedHash>)> = (0..8u32)
        .map(|i| {
            let conn: &dyn Storage = if i % 2 == 0 { store } else { other };
            let hash = format!("{:064x}", 0xf000 + i);
            (
                conn,
                vec![BlockedHash {
                    hash,
                    category: 1,
                    reference: None,
                }],
            )
        })
        .collect();
    let write = |i: usize| writers[i].0.blocklist_apply("bl", &writers[i].1, &[], "w");
    let (w0, w1, w2, w3, w4, w5, w6, w7) = tokio::join!(
        write(0),
        write(1),
        write(2),
        write(3),
        write(4),
        write(5),
        write(6),
        write(7)
    );
    let mut versions: Vec<u64> = [w0, w1, w2, w3, w4, w5, w6, w7]
        .into_iter()
        .map(|r| {
            let r = r.unwrap();
            assert_eq!(r.changed, 1);
            r.version
        })
        .collect();
    versions.sort();
    assert_eq!(versions, (base + 1..=base + 8).collect::<Vec<_>>());
    let h = header().await;
    assert_eq!((h.version, h.count), (base + 8, 14));
    assert_eq!(all_entries(other, "bl", 5).await.len(), 14);
    let late = all_changes(other, "bl", (base + 1, ""), 3).await;
    assert_eq!(late.len(), 8);
    assert!(late.iter().all(|c| c.version > base && !c.removed));

    // Clearing a reference is a change too.
    let with_ref = blocked('a', 1, Some("case-9"));
    let without = blocked('a', 1, None);
    let on_bl3 = |adds: Vec<BlockedHash>| async move {
        store
            .blocklist_apply("bl3", &adds, &[], "admin")
            .await
            .unwrap()
    };
    let in_bl3 = |version, n| ListVersion {
        epoch: x.epoch.clone(),
        ..changed(version, n)
    };
    assert_eq!(on_bl3(vec![with_ref]).await, in_bl3(1, 1));
    assert_eq!(on_bl3(vec![without.clone()]).await, in_bl3(2, 1));
    assert_eq!(on_bl3(vec![without.clone()]).await, in_bl3(2, 0));
    assert_eq!(all_entries(store, "bl3", 5).await, [without]);
}

/// Removing a list's entries by reference, and tombstones without one.
async fn exercise_blocklist_references(store: &dyn Storage) {
    let refused = store
        .blocklist_remove_reference("refs", "case-1", "admin")
        .await;
    assert!(
        matches!(refused, Err(StorageError::NoSuchList(ref l)) if l == "refs"),
        "{refused:?}"
    );
    let created = store.blocklist_create("refs").await.unwrap();
    let changed = |version, changed| ListVersion {
        version,
        epoch: created.epoch.clone(),
        changed,
    };
    let refused = store.blocklist_remove_reference("refs", "", "admin").await;
    assert!(
        matches!(refused, Err(StorageError::Invalid(_))),
        "{refused:?}"
    );
    let apply = |adds: Vec<BlockedHash>, removes: Vec<String>| async move {
        store
            .blocklist_apply("refs", &adds, &removes, "admin")
            .await
            .unwrap()
    };
    let remove = |reference: &'static str| async move {
        store
            .blocklist_remove_reference("refs", reference, "admin")
            .await
            .unwrap()
    };
    let header = || async { store.blocklist_header("refs").await.unwrap().unwrap() };

    // Three entries with `case-1`, of two categories; others with another
    // reference, one differing only in case, and none.
    let adds = vec![
        blocked('1', 1, Some("case-1")),
        blocked('2', 2, Some("case-1")),
        blocked('3', 1, Some("case-1")),
        blocked('4', 1, Some("case-2")),
        blocked('5', 1, Some("Case-1")),
        blocked('6', 1, None),
    ];
    assert_eq!(apply(adds, vec![]).await, changed(1, 6));
    // One of them removed by hash: its tombstone keeps no reference.
    assert_eq!(apply(vec![], vec![pdq('3')]).await, changed(2, 1));
    // The changes after version 1 (past every hash of it).
    let tomb = all_changes(store, "refs", (1, &pdq('f')), 10).await;
    assert_eq!(
        tomb,
        [BlocklistChange {
            entry: blocked('3', 1, None),
            removed: true,
            version: 2,
        }]
    );

    // A reference no active entry has: nothing, and no version.
    assert_eq!(remove("case-9").await, (changed(2, 0), vec![]));
    // Every active entry with it, exactly, under one version.
    assert_eq!(
        remove("case-1").await,
        (changed(3, 2), vec![pdq('1'), pdq('2')])
    );
    let h = header().await;
    assert_eq!((h.version, h.count), (3, 3));
    assert_eq!(
        all_entries(store, "refs", 10).await,
        [
            blocked('4', 1, Some("case-2")),
            blocked('5', 1, Some("Case-1")),
            blocked('6', 1, None),
        ]
    );
    // Their tombstones keep their category, not their reference.
    assert_eq!(
        all_changes(store, "refs", (2, &pdq('f')), 10).await,
        [
            BlocklistChange {
                entry: blocked('1', 1, None),
                removed: true,
                version: 3,
            },
            BlocklistChange {
                entry: blocked('2', 2, None),
                removed: true,
                version: 3,
            },
        ]
    );
    // Again: nothing left with it.
    assert_eq!(remove("case-1").await, (changed(3, 0), vec![]));
    // Added back with it, it goes the same way.
    assert_eq!(
        apply(vec![blocked('1', 1, Some("case-1"))], vec![]).await,
        changed(4, 1)
    );
    assert_eq!(remove("case-1").await, (changed(5, 1), vec![pdq('1')]));

    // However many share it, in one version.
    let many: Vec<BlockedHash> = (0..300u32)
        .map(|i| BlockedHash {
            hash: format!("{:064x}", 0xa000 + i),
            category: 1,
            reference: Some("batch".into()),
        })
        .collect();
    assert_eq!(apply(many.clone(), vec![]).await, changed(6, 300));
    let (written, hashes) = remove("batch").await;
    assert_eq!(written, changed(7, 300));
    assert_eq!(
        hashes,
        many.iter().map(|e| e.hash.clone()).collect::<Vec<_>>()
    );
    let h = header().await;
    assert_eq!((h.version, h.count), (7, 3));
    // Another list's entries with it are its own.
    store.blocklist_create("refs2").await.unwrap();
    store
        .blocklist_apply("refs2", &[blocked('4', 1, Some("case-2"))], &[], "admin")
        .await
        .unwrap();
    assert_eq!(remove("case-2").await, (changed(8, 1), vec![pdq('4')]));
    assert_eq!(
        all_entries(store, "refs2", 10).await,
        [blocked('4', 1, Some("case-2"))]
    );
}

/// After [`exercise_blocklist`] and rows of the wrong shape planted in `bl`:
/// reads leave them out.
async fn assert_blocklist_skips_malformed(store: &dyn Storage) {
    assert_eq!(all_entries(store, "bl", 3).await.len(), 14);
    let version = store.blocklist_header("bl").await.unwrap().unwrap().version;
    let changes = all_changes(store, "bl", (0, ""), 3).await;
    assert_eq!(changes.len(), 16);
    assert!(changes.iter().all(|c| c.version <= version));
    // Nor is one read by its hash.
    for bad in [0xbad1, 0xbad2, 0xbad3, 0xbad5, 0xbad6] {
        let hash = format!("{bad:064x}");
        assert_eq!(
            store.blocklist_get("bl", &hash).await.unwrap(),
            None,
            "{hash}"
        );
    }
    assert!(
        store
            .blocklist_get("bl", &pdq('c'))
            .await
            .unwrap()
            .is_some()
    );
}

/// Plants rows of the wrong shape (as written by hand) in the list `bl`.
async fn plant_malformed_entries(backend: &Backend) {
    match &backend.raw {
        Raw::Sqlite { pool, .. } => {
            for (hash, category, removed, version, reference) in [
                (format!("{:064x}", 0xbad1), "'x'", "0", "99", "NULL"),
                (pdq('A'), "1", "0", "99", "NULL"),
                (format!("{:064x}", 0xbad2), "1", "0", "'x'", "NULL"),
                (format!("{:064x}", 0xbad3), "-1", "0", "99", "NULL"),
                (format!("{:064x}", 0xbad4), "1", "2", "99", "NULL"),
                (format!("{:064x}", 0xbad5), "1", "'x'", "99", "NULL"),
                (format!("{:064x}", 0xbad6), "1", "0", "99", "x'05'"),
            ] {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "INSERT INTO pdq_entry
                        (list, hash, category, removed, version, reference, updated_at)
                     VALUES ('bl', '{hash}', {category}, {removed}, {version}, {reference}, 0)"
                )))
                .execute(pool)
                .await
                .unwrap();
            }
        }
        Raw::Surreal { client, .. } => {
            // Also rows whose fields don't match their record id.
            let (h7, h8, h9) = (
                format!("{:064x}", 0xbad7),
                format!("{:064x}", 0xbad8),
                format!("{:064x}", 0xbad9),
            );
            for (id, list, hash, category, removed, version, reference) in [
                (
                    None,
                    "'bl'",
                    format!("{:064x}", 0xbad1),
                    "'x'",
                    "false",
                    "99",
                    "NONE",
                ),
                (None, "'bl'", pdq('A'), "1", "false", "99", "NONE"),
                (
                    None,
                    "'bl'",
                    format!("{:064x}", 0xbad2),
                    "1",
                    "false",
                    "'x'",
                    "NONE",
                ),
                (
                    None,
                    "'bl'",
                    format!("{:064x}", 0xbad3),
                    "-1",
                    "false",
                    "99",
                    "NONE",
                ),
                (
                    None,
                    "'bl'",
                    format!("{:064x}", 0xbad5),
                    "1",
                    "'x'",
                    "99",
                    "NONE",
                ),
                (
                    None,
                    "'bl'",
                    format!("{:064x}", 0xbad6),
                    "1",
                    "false",
                    "99",
                    "5",
                ),
                (None, "'other'", h7.clone(), "1", "false", "99", "NONE"),
                (Some(h8), "'bl'", h9, "1", "false", "99", "NONE"),
            ] {
                let id = id.unwrap_or_else(|| hash.clone());
                client
                    .query(format!(
                        "CREATE pdq_entry:['bl', '{id}'] CONTENT {{
                            list: {list}, hash: '{hash}', category: {category},
                            removed: {removed}, version: {version}, reference: {reference}
                        }}"
                    ))
                    .await
                    .and_then(surrealdb::IndexedResults::check)
                    .unwrap();
            }
        }
    }
}

/// [`exercise_blocklist`] with a second connection to the backend's
/// database, then rows of the wrong shape planted and left out by reads.
async fn exercise_blocklist_on(backend: Backend, other: &dyn Storage) {
    exercise_blocklist(&*backend.store, other).await;
    plant_malformed_entries(&backend).await;
    assert_blocklist_skips_malformed(&*backend.store).await;
}

#[tokio::test]
async fn blocklist_writes_from_two_connections_agree_and_reads_leave_out_rows_of_the_wrong_shape() {
    let sqlite = SqliteScratch::create().await;
    let other = SqliteStorage::connect(&sqlite.config()).await.unwrap();
    exercise_blocklist_on(Backend::sqlite(&sqlite), &other).await;
    drop(other);
    drop(sqlite);

    let Some(scratch) = SurrealScratch::create().await else {
        return;
    };
    scratch
        .remove_after(async {
            let other = SurrealStorage::connect(&scratch.config()).await.unwrap();
            exercise_blocklist_on(Backend::surreal(&scratch), &other).await;
        })
        .await;
}

#[tokio::test]
async fn removing_by_reference_removes_every_active_entry_with_it_under_one_version() {
    on_every_backend(|backend| async move {
        exercise_blocklist_references(&*backend.store).await;
    })
    .await;
}

#[tokio::test]
async fn removing_by_reference_leaves_an_old_tombstone_that_kept_its_reference_alone() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        store.blocklist_create("old").await.unwrap();
        store
            .blocklist_apply(
                "old",
                &[
                    blocked('7', 1, Some("case-1")),
                    blocked('8', 1, Some("case-1")),
                    blocked('9', 1, Some("case-2")),
                ],
                &[],
                "admin",
            )
            .await
            .unwrap();
        // Removed by hand, keeping its reference, as removals did before
        // they cleared it.
        let h7 = pdq('7');
        match &backend.raw {
            Raw::Sqlite { pool, .. } => {
                sqlx::query("UPDATE pdq_entry SET removed = 1 WHERE list = 'old' AND hash = ?")
                    .bind(&h7)
                    .execute(pool)
                    .await
                    .unwrap();
                sqlx::query("UPDATE pdq_list SET count = count - 1 WHERE list = 'old'")
                    .execute(pool)
                    .await
                    .unwrap();
            }
            Raw::Surreal { client, .. } => {
                client
                    .query(format!(
                        "UPDATE pdq_entry:['old', '{h7}'] SET removed = true;
                         UPDATE pdq_list:old SET count -= 1;"
                    ))
                    .await
                    .and_then(surrealdb::IndexedResults::check)
                    .unwrap();
            }
        }
        let (written, hashes) = store
            .blocklist_remove_reference("old", "case-1", "admin")
            .await
            .unwrap();
        assert_eq!(
            (written.version, written.changed),
            (2, 1),
            "{}",
            backend.name
        );
        assert_eq!(hashes, [pdq('8')], "{}", backend.name);
        let header = store.blocklist_header("old").await.unwrap().unwrap();
        assert_eq!((header.version, header.count), (2, 1), "{}", backend.name);
        assert_eq!(
            all_changes(store, "old", (0, ""), 10).await,
            [
                BlocklistChange {
                    entry: blocked('7', 1, Some("case-1")),
                    removed: true,
                    version: 1,
                },
                BlocklistChange {
                    entry: blocked('9', 1, Some("case-2")),
                    removed: false,
                    version: 1,
                },
                BlocklistChange {
                    entry: blocked('8', 1, None),
                    removed: true,
                    version: 2,
                },
            ],
            "{}",
            backend.name
        );
        assert_eq!(
            store.blocklist_get("old", &pdq('9')).await.unwrap(),
            Some(blocked('9', 1, Some("case-2"))),
            "active entries keep theirs"
        );
    })
    .await;
}

#[tokio::test]
async fn surreal_a_write_to_a_list_whose_header_was_broken_fails_at_once_without_retries() {
    on_every_backend(|backend| async move {
        let Raw::Surreal { client, .. } = &backend.raw else {
            return;
        };
        let store = &*backend.store;
        store.blocklist_create("broken").await.unwrap();
        client
            .query("UPDATE pdq_list:broken SET version = 'x'")
            .await
            .and_then(surrealdb::IndexedResults::check)
            .unwrap();
        let started = Instant::now();
        let broken = store
            .blocklist_apply("broken", &[blocked('b', 1, None)], &[], "admin")
            .await;
        let Err(StorageError::Surreal(why)) = broken else {
            panic!("{broken:?}");
        };
        assert!(why.contains("Cannot perform addition"), "{why}");
        assert!(started.elapsed() < Duration::from_millis(500));
    })
    .await;
}
