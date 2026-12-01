//! A PDQ blocklist in the shared database: a write on one instance reaches
//! the others' copies within a poll, and a copy that can't follow the
//! database stays as it was rather than match against less.

use super::*;
use crate::EngineError;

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

/// [`pdq_db_model`] polled only when the test says (`sync_blocklists`).
fn pdq_db_model_unpolled(list: &str) -> String {
    pdq_db_model(list).replace("poll_secs = 1", "poll_secs = 3600")
}

/// The PDQ hash of the image `bytes`.
fn pdq_hex(bytes: &[u8]) -> String {
    let image = apollo_media::decode_image(bytes, None).unwrap();
    apollo_inference::pdq_hash(&image).0.to_string()
}

fn entry(hash: &str) -> apollo_domain::BlockedHash {
    apollo_domain::BlockedHash {
        hash: hash.to_string(),
        category: 1,
        reference: None,
    }
}

impl Instance {
    async fn load_blocklists(&self) -> Result<(), EngineError> {
        self.on(|e| async move { e.load_blocklists().await }).await
    }

    async fn block(&self, hash: &str) -> apollo_storage::ListVersion {
        let adds = vec![entry(hash)];
        self.on(move |e| async move { e.blocklist_add("known", adds, "admin").await.unwrap() })
            .await
    }

    async fn unblock(&self, hash: &str) -> apollo_storage::ListVersion {
        let removes = vec![hash.to_string()];
        self.on(
            move |e| async move { e.blocklist_remove("known", removes, "admin").await.unwrap() },
        )
        .await
    }

    /// The category names this instance answers for an upload of `bytes`.
    async fn hash_names(&self, fleet: &Fleet, bytes: &[u8]) -> Vec<String> {
        let task = self.hash_task(fleet, bytes).await;
        hash_names(&task).unwrap_or_else(|| panic!("no classification in {task:?}"))
    }

    /// This instance's finished task for an upload of `bytes` through `hash`.
    async fn hash_task(&self, fleet: &Fleet, bytes: &[u8]) -> Task {
        let submission = Submission {
            run: Run::Models(vec!["hash".into()]),
            ..uploaded(&self.stage(bytes))
        };
        let t = self.submit(submission).await.id;
        self.wait_idle().await;
        fleet.log.delivered(self.who, &t).await;
        fleet.task(&t).await
    }

    fn copy_version(&self) -> Option<u64> {
        self.engine.blocklist_copy_version("known")
    }

    /// One sync pass over this instance's lists, now.
    async fn poll(&self) {
        self.on(|e| async move { e.sync_blocklists().await }).await;
    }

    fn copy_has(&self, hash: &str) -> bool {
        self.engine.blocklist_copy_has("known", hash)
    }

    fn sync_failures(&self) -> u64 {
        self.sync_failures_of("known")
    }

    fn sync_failures_of(&self, list: &str) -> u64 {
        self.engine
            .inner
            .metrics
            .blocklist(list)
            .sync_failures
            .load(Ordering::SeqCst)
    }
}

/// Not ignored: what the lists are for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_on_one_instance_reaches_the_others_within_a_poll() {
    fleet_test(|fleet| async move {
        fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start("a", &pdq_db_model("known")).await;
        let b = fleet.start("b", &pdq_db_model("known")).await;
        a.load_blocklists().await.unwrap();
        b.load_blocklists().await.unwrap();
        let image = ppm(64, 64, 7);
        let hash = pdq_hex(&image);
        assert!(a.hash_names(&fleet, &image).await.is_empty());

        // A matches at once, B within two polls.
        assert_eq!(a.block(&hash).await.version, 1);
        assert_eq!(a.hash_names(&fleet, &image).await, ["known"]);
        assert!(
            wait_within(2 * POLL, || b.copy_version() == Some(1)).await,
            "B didn't sync within two polls"
        );
        assert_eq!(b.hash_names(&fleet, &image).await, ["known"]);

        // A removal the same way.
        assert_eq!(b.unblock(&hash).await.version, 2);
        assert!(b.hash_names(&fleet, &image).await.is_empty());
        assert!(
            wait_within(2 * POLL, || a.copy_version() == Some(2)).await,
            "A didn't sync within two polls"
        );
        assert!(a.hash_names(&fleet, &image).await.is_empty());
        assert_eq!((a.sync_failures(), b.sync_failures()), (0, 0));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_by_reference_reaches_the_others_within_a_poll() {
    fleet_test(|fleet| async move {
        fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start("a", &pdq_db_model("known")).await;
        let b = fleet.start("b", &pdq_db_model("known")).await;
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
            "B didn't sync within two polls"
        );
        assert_eq!(b.hash_names(&fleet, &image).await, ["known"]);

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
        assert!(b.hash_names(&fleet, &image).await.is_empty());
        assert!(
            wait_within(2 * POLL, || a.copy_version() == Some(2)).await,
            "A didn't sync within two polls"
        );
        assert!(!a.copy_has(&hash) && !a.copy_has(&other));
        assert!(a.hash_names(&fleet, &image).await.is_empty());
        assert_eq!((a.sync_failures(), b.sync_failures()), (0, 0));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_poll_the_database_doesnt_answer_keeps_the_copy() {
    fleet_test(|fleet| async move {
        fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start("a", &pdq_db_model("known")).await;
        // B polls only when the test says, so no later poll catches up
        // before the test has looked.
        let b = fleet
            .start(
                "b",
                &format!("{SHORT_TIMEOUT}{}", pdq_db_model_unpolled("known")),
            )
            .await;
        a.load_blocklists().await.unwrap();
        b.load_blocklists().await.unwrap();
        let image = ppm(64, 64, 7);
        let hash = pdq_hex(&image);

        let held = b.hold_storage(1, |c| matches!(c, Call::BlocklistPoll(_)));
        let polling = b.spawn(|e| async move { e.sync_blocklists().await });
        held.entered("b polls").await;
        a.block(&hash).await;
        // B's poll gives up after the database timeout: counted, and B keeps
        // matching against its copy.
        polling.await.unwrap();
        assert_eq!(b.sync_failures(), 1);
        assert_eq!(b.copy_version(), Some(0));
        assert!(b.hash_names(&fleet, &image).await.is_empty());

        // The next poll catches up.
        b.poll().await;
        assert_eq!(b.copy_version(), Some(1));
        assert_eq!(b.hash_names(&fleet, &image).await, ["known"]);
        assert_eq!(b.sync_failures(), 1);
    })
    .await;
}

/// A write lands while the writer's copy is behind another instance's write:
/// applying it to the copy directly would skip that one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_after_another_instances_write_applies_both() {
    fleet_test(|fleet| async move {
        fleet.store.blocklist_create("known").await.unwrap();
        // A polls only when the test says, so only its write can bring its
        // copy up.
        let a = fleet.start("a", &pdq_db_model_unpolled("known")).await;
        let b = fleet.start("b", &pdq_db_model("known")).await;
        a.load_blocklists().await.unwrap();
        b.load_blocklists().await.unwrap();
        let (first, second) = (ppm(64, 64, 7), ppm(64, 64, 99));
        let (first_hash, second_hash) = (pdq_hex(&first), pdq_hex(&second));

        // B writes version 1 while A's copy stays at 0; A's write is
        // version 2, and returns once A's copy has both.
        assert_eq!(b.block(&first_hash).await.version, 1);
        assert_eq!(a.copy_version(), Some(0));
        assert_eq!(a.block(&second_hash).await.version, 2);
        assert_eq!(a.copy_version(), Some(2), "read your writes");
        assert!(
            a.copy_has(&first_hash) && a.copy_has(&second_hash),
            "A's copy skipped B's write"
        );
        assert_eq!(a.hash_names(&fleet, &first).await, ["known"]);
        assert_eq!(a.hash_names(&fleet, &second).await, ["known"]);
        assert_eq!(a.sync_failures(), 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_instance_whose_list_never_loaded_fails_its_tasks() {
    fleet_test(|fleet| async move {
        // No list in the database: it never loads.
        let a = fleet.start("a", &pdq_db_model("known")).await;
        a.load_blocklists().await.unwrap();
        assert_eq!(a.copy_version(), None);
        let task = a.hash_task(&fleet, &ppm(64, 64, 7)).await;
        let result = &task.items[0].results["hash"];
        assert_eq!(
            (result.state, &result.output),
            (ModelState::Failed, &None),
            "a model whose list never loaded came back done: {task:?}"
        );
        assert_eq!(
            result.error.as_ref().map(|e| e.kind),
            Some(apollo_domain::ErrorKind::ModelUnavailable)
        );
    })
    .await;
}

/// A list not in the database yet (a first start, or a renamed list) isn't
/// taken for an empty one, and loads once it is created.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_list_stays_unloaded_until_it_is_created() {
    fleet_test(|fleet| async move {
        fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start("a", &pdq_db_model("known")).await;
        a.load_blocklists().await.unwrap();
        // Another name has no rows.
        let b = fleet.start("b", &pdq_db_model("renamed")).await;
        b.load_blocklists().await.unwrap();
        assert_eq!(b.engine.blocklist_copy_version("renamed"), None);
        assert!(b.sync_failures_of("renamed") >= 1, "the load didn't count");

        // Created elsewhere: B's next poll loads it.
        fleet.store.blocklist_create("renamed").await.unwrap();
        assert!(
            wait_within(2 * POLL, || b.engine.blocklist_copy_version("renamed")
                == Some(0))
            .await,
            "B didn't load the new list within two polls"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_going_back_or_made_again_keeps_the_copy() {
    fleet_test(|fleet| async move {
        let created = fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start("a", &pdq_db_model("known")).await;
        a.load_blocklists().await.unwrap();
        let hash = "ab".repeat(32);
        a.block(&hash).await;
        a.block(&"cd".repeat(32)).await;
        assert_eq!(a.copy_version(), Some(2));

        // A restored database: the version went back.
        fleet
            .db
            .set_blocklist_header("known", 1, &created.epoch)
            .await;
        wait_until("a counts a failed sync", || a.sync_failures() >= 1).await;
        assert_eq!(a.copy_version(), Some(2));
        assert!(a.copy_has(&hash));

        // Another list by that name (another epoch), at a later version.
        fleet.db.set_blocklist_header("known", 5, "another").await;
        let failed = a.sync_failures();
        wait_until("a counts another failed sync", || {
            a.sync_failures() > failed
        })
        .await;
        assert_eq!(a.copy_version(), Some(2));
        assert!(a.copy_has(&hash));
    })
    .await;
}

/// A restored database whose version catches up with the copy's: the
/// history behind the version differs, so the copy never follows it again,
/// and every later pass and write still counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_list_stays_diverged_once_its_version_catches_up() {
    fleet_test(|fleet| async move {
        let created = fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start("a", &pdq_db_model_unpolled("known")).await;
        a.load_blocklists().await.unwrap();
        let hash = |n: u8| format!("{n:02x}").repeat(32);
        a.block(&hash(1)).await;
        a.block(&hash(2)).await;
        assert_eq!(a.copy_version(), Some(2));

        // Restored to version 1: the next poll sees it.
        fleet
            .db
            .set_blocklist_header("known", 1, &created.epoch)
            .await;
        a.poll().await;
        assert_eq!(a.sync_failures(), 1);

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
        assert_eq!(a.sync_failures(), 2);
        // A write through A: the copy doesn't take it either.
        assert_eq!(a.block(&hash(5)).await.version, 4);
        assert_eq!(a.sync_failures(), 3);
        assert_eq!(a.copy_version(), Some(2));
        for n in [3, 4, 5] {
            assert!(!a.copy_has(&hash(n)), "the copy took hash {n}");
        }
        assert!(a.copy_has(&hash(1)) && a.copy_has(&hash(2)));
    })
    .await;
}

/// A write through an instance after a restore, with no poll between: its
/// version, not after the copy's, shows the restore, and the write after it
/// (at the copy's version + 1) isn't applied onto the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_after_a_restore_is_not_applied_to_the_copy() {
    fleet_test(|fleet| async move {
        let created = fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start("a", &pdq_db_model_unpolled("known")).await;
        a.load_blocklists().await.unwrap();
        let hash = |n: u8| format!("{n:02x}").repeat(32);
        a.block(&hash(1)).await;
        a.block(&hash(2)).await;
        fleet
            .db
            .set_blocklist_header("known", 1, &created.epoch)
            .await;

        assert_eq!(a.block(&hash(3)).await.version, 2);
        assert_eq!(a.sync_failures(), 1, "the restore went unseen");
        assert_eq!(a.block(&hash(4)).await.version, 3);
        assert_eq!(a.sync_failures(), 2);
        assert_eq!(a.copy_version(), Some(2));
        assert!(!a.copy_has(&hash(3)) && !a.copy_has(&hash(4)));
        a.poll().await;
        assert_eq!(a.sync_failures(), 3);
        assert_eq!(a.copy_version(), Some(2));
    })
    .await;
}

/// A write to a list made again under the copy's name, at the version just
/// after the copy's: its epoch shows it is another list, so it isn't merged
/// into the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_to_a_list_made_again_is_not_merged_into_the_copy() {
    fleet_test(|fleet| async move {
        let created = fleet.store.blocklist_create("known").await.unwrap();
        let a = fleet.start("a", &pdq_db_model_unpolled("known")).await;
        a.load_blocklists().await.unwrap();
        let hash = |n: u8| format!("{n:02x}").repeat(32);
        a.block(&hash(1)).await;
        fleet.db.set_blocklist_header("known", 1, "another").await;

        let written = a.block(&hash(2)).await;
        assert_eq!((written.version, written.epoch.as_str()), (2, "another"));
        assert_ne!(written.epoch, created.epoch);
        assert_eq!(a.sync_failures(), 1);
        assert_eq!(a.copy_version(), Some(1));
        assert!(!a.copy_has(&hash(2)), "another list's write was merged");
        a.poll().await;
        assert_eq!(a.sync_failures(), 2);
    })
    .await;
}
