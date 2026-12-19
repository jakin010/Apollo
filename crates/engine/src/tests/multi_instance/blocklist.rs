//! A PDQ blocklist in the shared database, on the engine handle: a write on
//! one instance reaches the others' copies within a poll, and a copy that
//! can't follow the database stays as it was rather than match against
//! less. The matches are Classify runs of the pdq model `hash`.

use std::time::Duration;

use apollo_domain::ErrorKind;
use apollo_domain::task::StepState;

use super::instance::entry;
use super::{Call, fleet_test, scratch_fleet_test, wait_until};
use crate::testing::{pdq_hex, ppm, wait_within};

/// How often the instances poll their lists.
const POLL: Duration = Duration::from_secs(1);

/// A `[models.hash]` matching against the database list `list` (categories
/// 1 = known, 2 = other) at the default distance, polled every [`POLL`].
fn pdq_db_model(list: &str) -> String {
    format!(
        "[blocklist]\npoll_secs = {}\n\
         [models.hash]\narchitecture = \"pdq\"\nhash_source = \"database\"\nlist = \"{list}\"\n\
         categories = {{ 1 = \"known\", 2 = \"other\" }}\nmax_distance = 31\nmin_quality = 0\n",
        POLL.as_secs()
    )
}

/// A one-second database timeout, so a held poll gives up within a second.
const SHORT_TIMEOUT: &str = "[database]\ntimeout = 1\n";

/// [`pdq_db_model`] polled only when the test says ([`Instance::poll`]).
///
/// [`Instance::poll`]: super::Instance::poll
fn pdq_db_model_unpolled(list: &str) -> String {
    pdq_db_model(list).replace("poll_secs = 1", "poll_secs = 3600")
}

/// What the lists are for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_on_one_instance_reaches_the_others_within_a_poll() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start_handle("a", &pdq_db_model("known")).await;
        let b = fleet.start_handle("b", &pdq_db_model("known")).await;
        a.load_blocklists().await.unwrap();
        b.load_blocklists().await.unwrap();
        let image = ppm(64, 64, 7);
        let hash = pdq_hex(&image);
        assert!(a.hash_names(&image).await.is_empty(), "{backend}");

        // A matches at once, B within two polls.
        assert_eq!(a.block(&hash).await.version, 1);
        assert_eq!(a.hash_names(&image).await, ["known"], "{backend}");
        assert!(
            wait_within(2 * POLL, || b.copy_version() == Some(1)).await,
            "{backend}: B didn't sync within two polls"
        );
        assert_eq!(b.hash_names(&image).await, ["known"], "{backend}");

        // A removal the same way.
        assert_eq!(b.unblock(&hash).await.version, 2);
        assert!(b.hash_names(&image).await.is_empty(), "{backend}");
        assert!(
            wait_within(2 * POLL, || a.copy_version() == Some(2)).await,
            "{backend}: A didn't sync within two polls"
        );
        assert!(a.hash_names(&image).await.is_empty(), "{backend}");
        assert_eq!((a.sync_failures().await, b.sync_failures().await), (0, 0));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_by_reference_reaches_the_others_within_a_poll() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start_handle("a", &pdq_db_model("known")).await;
        let b = fleet.start_handle("b", &pdq_db_model("known")).await;
        a.load_blocklists().await.unwrap();
        b.load_blocklists().await.unwrap();
        let image = ppm(64, 64, 7);
        let hash = pdq_hex(&image);
        let other = "ab".repeat(32);
        let case = |hash: &str| apollo_domain::BlockedHash {
            reference: Some("case 7".into()),
            ..entry(hash)
        };
        let adds = vec![case(&hash), case(&other)];
        let added = a
            .on(move |e| async move { e.blocklist_add("known", adds, "admin").await.unwrap() })
            .await;
        assert_eq!(added.version, 1);
        assert!(
            wait_within(2 * POLL, || b.copy_version() == Some(1)).await,
            "{backend}: B didn't sync within two polls"
        );
        assert_eq!(b.hash_names(&image).await, ["known"], "{backend}");

        // Removed on B by their reference: gone there at once, and on A
        // within two polls.
        let removed = b
            .on(|e| async move {
                e.blocklist_remove_reference("known", "case 7", "admin")
                    .await
                    .unwrap()
            })
            .await;
        assert_eq!((removed.version, removed.changed), (2, 2));
        assert!(b.hash_names(&image).await.is_empty(), "{backend}");
        assert!(
            wait_within(2 * POLL, || a.copy_version() == Some(2)).await,
            "{backend}: A didn't sync within two polls"
        );
        assert!(!a.copy_has(&hash) && !a.copy_has(&other), "{backend}");
        assert!(a.hash_names(&image).await.is_empty(), "{backend}");
        assert_eq!((a.sync_failures().await, b.sync_failures().await), (0, 0));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_poll_the_database_doesnt_answer_keeps_the_copy() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start_handle("a", &pdq_db_model("known")).await;
        // B polls only when the test says, so no later poll catches up
        // before the test has looked.
        let b_toml = format!("{SHORT_TIMEOUT}{}", pdq_db_model_unpolled("known"));
        let b = fleet.start_handle("b", &b_toml).await;
        a.load_blocklists().await.unwrap();
        b.load_blocklists().await.unwrap();
        let image = ppm(64, 64, 7);
        let hash = pdq_hex(&image);

        let held = b.hold_storage(1, |c| matches!(c, Call::BlocklistHeader(_)));
        let polling = b.spawn(|e| async move { e.sync_blocklists().await });
        held.entered("b polls").await;
        a.block(&hash).await;
        // B's poll gives up after the database timeout: counted, and B keeps
        // matching against its copy.
        polling.await.unwrap();
        assert_eq!(b.sync_failures().await, 1, "{backend}");
        assert_eq!(b.copy_version(), Some(0), "{backend}");
        assert!(b.hash_names(&image).await.is_empty(), "{backend}");

        // The next poll catches up.
        b.poll().await;
        assert_eq!(b.copy_version(), Some(1), "{backend}");
        assert_eq!(b.hash_names(&image).await, ["known"], "{backend}");
        assert_eq!(b.sync_failures().await, 1, "{backend}");
    })
    .await;
}

/// A write lands while the writer's copy is behind another instance's write:
/// applying it to the copy directly would skip that one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_after_another_instances_write_applies_both() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        fleet.store.blocklist_create("known").await.unwrap();
        // A polls only when the test says, so only its write can bring its
        // copy up.
        let a = fleet
            .start_handle("a", &pdq_db_model_unpolled("known"))
            .await;
        let b = fleet.start_handle("b", &pdq_db_model("known")).await;
        a.load_blocklists().await.unwrap();
        b.load_blocklists().await.unwrap();
        let (first, second) = (ppm(64, 64, 7), ppm(64, 64, 99));
        let (first_hash, second_hash) = (pdq_hex(&first), pdq_hex(&second));

        // B writes version 1 while A's copy stays at 0; A's write is
        // version 2, and returns once A's copy has both.
        assert_eq!(b.block(&first_hash).await.version, 1);
        assert_eq!(a.copy_version(), Some(0));
        assert_eq!(a.block(&second_hash).await.version, 2);
        assert_eq!(a.copy_version(), Some(2), "{backend}: read your writes");
        assert!(
            a.copy_has(&first_hash) && a.copy_has(&second_hash),
            "{backend}: A's copy skipped B's write"
        );
        assert_eq!(a.hash_names(&first).await, ["known"], "{backend}");
        assert_eq!(a.hash_names(&second).await, ["known"], "{backend}");
        assert_eq!(a.sync_failures().await, 0, "{backend}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_whose_list_never_loaded_fails_its_tasks() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        // No list in the database: it never loads.
        let a = fleet.start_handle("a", &pdq_db_model("known")).await;
        a.load_blocklists().await.unwrap();
        assert_eq!(a.copy_version(), None);
        let task = a.hash_task(ppm(64, 64, 7)).await;
        let result = task
            .results
            .iter()
            .find(|r| r.model.as_str() == "hash")
            .unwrap_or_else(|| panic!("{backend}: no result of hash in {task:?}"));
        assert_eq!(
            (&result.state, &result.value),
            (&StepState::Failed, &None),
            "{backend}: a model whose list never loaded came back done: {task:?}"
        );
        assert_eq!(
            result.error.as_ref().map(|e| e.kind),
            Some(ErrorKind::ModelUnavailable),
            "{backend}"
        );
    })
    .await;
}

/// A list not in the database yet (a first start, or a renamed list) isn't
/// taken for an empty one, and loads once it is created.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_list_stays_unloaded_until_it_is_created() {
    fleet_test(async |fleet| {
        let backend = fleet.backend;
        fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start_handle("a", &pdq_db_model("known")).await;
        a.load_blocklists().await.unwrap();
        // Another name has no rows.
        let b = fleet.start_handle("b", &pdq_db_model("renamed")).await;
        b.load_blocklists().await.unwrap();
        assert_eq!(b.copy_version_of("renamed"), None, "{backend}");
        assert!(
            b.sync_failures_of("renamed").await >= 1,
            "{backend}: the load didn't count"
        );

        // Created elsewhere: B's next poll loads it.
        fleet.store.blocklist_create("renamed").await.unwrap();
        assert!(
            wait_within(2 * POLL, || b.copy_version_of("renamed") == Some(0)).await,
            "{backend}: B didn't load the new list within two polls"
        );
    })
    .await;
}

/// A restored database: the list's version went back. The copy stays as it
/// was, and the sync counts a failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_going_back_keeps_the_copy() {
    scratch_fleet_test(async |fleet, scratch| {
        let backend = fleet.backend;
        let created = fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start_handle("a", &pdq_db_model("known")).await;
        a.load_blocklists().await.unwrap();
        let hash = "ab".repeat(32);
        a.block(&hash).await;
        a.block(&"cd".repeat(32)).await;
        assert_eq!(a.copy_version(), Some(2));

        scratch
            .set_blocklist_header("known", 1, &created.epoch)
            .await;
        wait_until("a counts a failed sync", async || {
            a.sync_failures().await >= 1
        })
        .await;
        assert_eq!(a.copy_version(), Some(2), "{backend}");
        assert!(a.copy_has(&hash), "{backend}");
    })
    .await;
}

/// Another list by that name (another epoch) at a later version, on a list
/// that hasn't diverged before: the poll sees the epoch changed, keeps the
/// copy, and counts a failure, rather than reading the other list's changes
/// after the copy's version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_made_again_keeps_the_copy() {
    scratch_fleet_test(async |fleet, scratch| {
        let backend = fleet.backend;
        fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet
            .start_handle("a", &pdq_db_model_unpolled("known"))
            .await;
        a.load_blocklists().await.unwrap();
        let hash = "ab".repeat(32);
        a.block(&hash).await;
        a.block(&"cd".repeat(32)).await;
        assert_eq!(a.copy_version(), Some(2));
        assert_eq!(a.sync_failures().await, 0, "{backend}");

        scratch.set_blocklist_header("known", 5, "another").await;
        a.poll().await;
        assert_eq!(a.sync_failures().await, 1, "{backend}");
        assert_eq!(a.copy_version(), Some(2), "{backend}");
        assert!(a.copy_has(&hash), "{backend}");
    })
    .await;
}

/// A restored database whose version catches up with the copy's: the
/// history behind the version differs, so the copy never follows it again,
/// and every later pass and write still counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_list_stays_diverged_once_its_version_catches_up() {
    scratch_fleet_test(async |fleet, scratch| {
        let backend = fleet.backend;
        let created = fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet
            .start_handle("a", &pdq_db_model_unpolled("known"))
            .await;
        a.load_blocklists().await.unwrap();
        let hash = |n: u8| format!("{n:02x}").repeat(32);
        a.block(&hash(1)).await;
        a.block(&hash(2)).await;
        assert_eq!(a.copy_version(), Some(2));

        // Restored to version 1: the next poll sees it.
        scratch
            .set_blocklist_header("known", 1, &created.epoch)
            .await;
        a.poll().await;
        assert_eq!(a.sync_failures().await, 1, "{backend}");

        // Writes elsewhere take it past the copy's version, with another
        // history: a poll would otherwise read only version 3.
        for n in [3, 4] {
            fleet
                .store
                .blocklist_apply("known", &[entry(&hash(n))], &[], "admin")
                .await
                .unwrap();
        }
        a.poll().await;
        assert_eq!(a.sync_failures().await, 2, "{backend}");
        // A write through A: the copy doesn't take it either.
        assert_eq!(a.block(&hash(5)).await.version, 4);
        assert_eq!(a.sync_failures().await, 3, "{backend}");
        assert_eq!(a.copy_version(), Some(2), "{backend}");
        for n in [3, 4, 5] {
            assert!(!a.copy_has(&hash(n)), "{backend}: the copy took hash {n}");
        }
        assert!(a.copy_has(&hash(1)) && a.copy_has(&hash(2)), "{backend}");
    })
    .await;
}

/// A write through an instance after a restore, with no poll between: its
/// version, not after the copy's, shows the restore, and the write after it
/// (at the copy's version + 1) isn't applied onto the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_after_a_restore_is_not_applied_to_the_copy() {
    scratch_fleet_test(async |fleet, scratch| {
        let backend = fleet.backend;
        let created = fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet
            .start_handle("a", &pdq_db_model_unpolled("known"))
            .await;
        a.load_blocklists().await.unwrap();
        let hash = |n: u8| format!("{n:02x}").repeat(32);
        a.block(&hash(1)).await;
        a.block(&hash(2)).await;
        scratch
            .set_blocklist_header("known", 1, &created.epoch)
            .await;

        assert_eq!(a.block(&hash(3)).await.version, 2);
        assert_eq!(
            a.sync_failures().await,
            1,
            "{backend}: the restore went unseen"
        );
        assert_eq!(a.block(&hash(4)).await.version, 3);
        assert_eq!(a.sync_failures().await, 2, "{backend}");
        assert_eq!(a.copy_version(), Some(2), "{backend}");
        assert!(!a.copy_has(&hash(3)) && !a.copy_has(&hash(4)), "{backend}");
        a.poll().await;
        assert_eq!(a.sync_failures().await, 3, "{backend}");
        assert_eq!(a.copy_version(), Some(2), "{backend}");
    })
    .await;
}

/// A write to a list made again under the copy's name, at the version just
/// after the copy's: its epoch shows it is another list, so it isn't merged
/// into the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_to_a_list_made_again_is_not_merged_into_the_copy() {
    scratch_fleet_test(async |fleet, scratch| {
        let backend = fleet.backend;
        let created = fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet
            .start_handle("a", &pdq_db_model_unpolled("known"))
            .await;
        a.load_blocklists().await.unwrap();
        let hash = |n: u8| format!("{n:02x}").repeat(32);
        a.block(&hash(1)).await;
        scratch.set_blocklist_header("known", 1, "another").await;

        let written = a.block(&hash(2)).await;
        assert_eq!((written.version, written.epoch.as_str()), (2, "another"));
        assert_ne!(written.epoch, created.epoch);
        assert_eq!(a.sync_failures().await, 1, "{backend}");
        assert_eq!(a.copy_version(), Some(1), "{backend}");
        assert!(
            !a.copy_has(&hash(2)),
            "{backend}: another list's write was merged"
        );
        a.poll().await;
        assert_eq!(a.sync_failures().await, 2, "{backend}");
    })
    .await;
}
