//! Cancels and terminal states: the stop signal is in-process, and state
//! writes don't check what another instance wrote meanwhile.

use std::time::{Duration, Instant};

use apollo_domain::{
    Classification, Input, ItemState, MediaKind, ModelOutput, ModelState, TaskState,
};
use apollo_storage::{ClaimMode, Fence};

use super::{Call, LEASE, Origin, Reply, SHORT_LEASE, fleet_test, wait_until};
use crate::scheduler::blake3_hex;
use crate::testing::{NSFW, WAIT, wait_within};
use crate::{Run, Submission};

/// `[app] max_concurrent = 1`, so a test can take the only slot.
fn one_slot(models: &str) -> String {
    format!("[app]\nmax_concurrent = 1\n{models}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_through_another_instance_doesnt_stop_the_task() {
    fleet_test(|fleet| async move {
        // A renews its lease every third of a second: that's how it learns.
        let a = fleet
            .start("a", &one_slot(&format!("{SHORT_LEASE}{NSFW}")))
            .await;
        let b = fleet.start("b", NSFW).await;
        // A's item waits for A's only slot.
        let slot = a.engine.inner.gate.clone().acquire(0).await;
        let t = a.submit(Submission::local_file()).await.id;
        wait_until("a's item waits for a slot", || a.slots_waiting() == 1).await;

        b.cancel(&t).await;
        // Cancelled on A, the wait would end at once (see the engine test
        // a_cancelled_item_waiting_for_a_slot_gives_back_its_place). From B, A
        // can only learn of it when it next renews its lease.
        let stopped = wait_within(WAIT, || a.in_flight() == 0).await;
        let b_tokens = b.runs();

        drop(slot);
        a.wait_idle().await;
        fleet.log.delivered("a", &t).await;
        let item = fleet.task(&t).await.items[0].state;

        assert_eq!(
            (stopped, item, b_tokens),
            (true, ItemState::Cancelled, 0),
            "a cancel through B didn't reach A: (A's item stopped waiting, its \
             final state, cancel signals B keeps for tasks it doesn't run)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finishing_overwrites_a_cancel_from_another_instance() {
    fleet_test(|fleet| async move {
        let a = fleet.start("a", NSFW).await;
        let b = fleet.start("b", NSFW).await;
        // A's item has failed; A has read the task to roll it up, and is about
        // to write it failed.
        let hold = a.hold_storage(
            1,
            |c| matches!(c, Call::SetTaskState(_, s, _) if s.is_terminal()),
        );
        let t = a.submit(Submission::local_file()).await.id;
        hold.entered("a marks the task failed").await;

        b.cancel(&t).await;
        let cancelled = fleet.task(&t).await.state;
        hold.release();
        a.wait_idle().await;
        fleet.log.delivered("a", &t).await;

        assert_eq!(
            (cancelled, fleet.task(&t).await.state),
            (TaskState::Cancelled, TaskState::Cancelled),
            "A's rollup overwrote the cancel B had just written: (after the cancel, at the end)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_runner_overwrites_a_finished_result() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let url = origin.url("/t.png");
        let url = url.as_str();
        let a = fleet
            .start("a", &one_slot(&format!("[cache]\n{NSFW}")))
            .await;
        let b = fleet.start("b", &format!("[cache]\n{NSFW}")).await;
        // A's item missed the result cache and waits for A's only slot.
        let slot = a.engine.inner.gate.clone().acquire(0).await;
        let t = a.submit(Submission::image_at(url)).await.id;
        wait_until("a's item waits for a slot", || a.slots_waiting() == 1).await;

        // Meanwhile another task's result for this input is cached, and B
        // runs its own copy of the task, as a takeover does: it finishes it
        // from the cache.
        let content = blake3_hex(b"the image");
        let key = b.engine.cache_key("nsfw").unwrap();
        fleet
            .store
            .url_cache_store(
                &t,
                &blake3_hex(url.as_bytes()),
                "nsfw",
                &key,
                &content,
                Fence::Unchecked,
            )
            .await
            .unwrap();
        fleet
            .store
            .cache_store(
                &t,
                &content,
                "nsfw",
                &key,
                &ModelOutput::Classification(Classification::default()),
                Fence::Unchecked,
            )
            .await
            .unwrap();
        fleet.db.expire_lease(&t, Duration::from_secs(1)).await;
        assert!(b.take(&t, ClaimMode::Expired).await);
        fleet.log.delivered("b", &t).await;
        let by_b = fleet.task(&t).await;
        assert_eq!(
            (by_b.state, by_b.items[0].results["nsfw"].state),
            (TaskState::Completed, ModelState::Done),
            "B finished it from the cache"
        );

        // Then A's item gets its slot, and downloads the input (its look at
        // the cache was before the result was there).
        drop(slot);
        tokio::join!(a.wait_idle(), async {
            if let Some(download) = origin.next_within(Duration::from_secs(5)).await {
                download.reply(Reply::Garbage);
            }
        });
        let a_wrote = wait_within(Duration::from_secs(2), || {
            fleet
                .log
                .count(|who, c| who == "a" && matches!(c, Call::WebhookDelivered(..)))
                > 0
        })
        .await;
        let end = fleet.task(&t).await;

        assert_eq!(
            (
                end.items[0].state,
                end.items[0].results["nsfw"].state,
                fleet.log.finished(&t).len(),
                a_wrote,
            ),
            (ItemState::Completed, ModelState::Done, 1, false),
            "A ran the item B had finished and overwrote its result: (item, \
             result, finished webhooks, A sent one)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_through_another_instance_stops_the_run_and_removes_its_upload() {
    fleet_test(|fleet| async move {
        // A renews its lease every third of a second: that's how it learns.
        let a = fleet
            .start("a", &one_slot(&format!("{SHORT_LEASE}{NSFW}")))
            .await;
        let b = fleet.start("b", NSFW).await;
        // A's item waits for A's only slot; its upload is staged on A.
        let slot = a.engine.inner.gate.clone().acquire(0).await;
        let path = a.stage(b"not an image");
        let t = a.submit(Submission::uploaded(&path)).await.id;
        wait_until("a's item waits for a slot", || a.slots_waiting() == 1).await;

        let id = t.clone();
        let tomb = b
            .on(move |e| async move { e.delete_task(&id).await.unwrap() })
            .await;
        assert_eq!(tomb.state, TaskState::Deleted);
        let deleted_at = Instant::now();
        // A finds its claim gone at its next renewal: the item stops waiting,
        // and the run removes the upload B couldn't reach.
        let stopped = wait_within(WAIT, || a.in_flight() == 0).await;
        let stopped_in = deleted_at.elapsed();
        wait_until("a removes the upload", || !path.exists()).await;
        drop(slot);
        a.wait_idle().await;
        // Time for anything A might still write to land.
        tokio::time::sleep(LEASE).await;

        let deleted = fleet
            .log
            .lock()
            .iter()
            .position(|(who, c)| *who == "b" && *c == Call::Delete(t.clone(), true))
            .expect("b deleted the task");
        let a_wrote: Vec<Call> = fleet.log.lock()[deleted..]
            .iter()
            .filter(|(who, _)| *who == "a")
            .map(|(_, c)| c.clone())
            .filter(|c| {
                matches!(
                    c,
                    Call::SetTaskState(_, _, true)
                        | Call::SetItemState(_, _, _, true)
                        | Call::ModelResult(..)
                        | Call::AppendSamples(_, true)
                        | Call::WebhookDelivered(..)
                        | Call::Webhook(..)
                )
            })
            .collect();
        let events = fleet
            .log
            .count(|_, c| matches!(c, Call::Webhook(id, ..) if *id == t));

        assert!(stopped, "a's run never stopped");
        assert!(
            stopped_in < LEASE,
            "a's run stopped {stopped_in:?} after the delete, not within a renewal"
        );
        assert_eq!(
            (a_wrote, events, fleet.task(&t).await),
            (Vec::new(), 0, tomb),
            "after the delete: (A's writes, webhook events for the task, the tombstone)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scan_whose_task_another_instance_deletes_saves_no_more_frames() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    fleet_test(|fleet| async move {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("list.txt");
        std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
        // One frame per checkpoint, six frames. A renews its lease so rarely
        // that only the fence can stop its writes.
        let pdq = format!(
            "[cache]\n[models.hash]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
             categories = {{ 1 = \"known\" }}\nmin_quality = 0\nmax_concurrent = 1\n\
             video_strategy = \"s\"\n[strategies.s]\n[[strategies.s.sampling]]\n\
             step = 1\nmethod = \"uniform\"\ncount = 6\n",
            list.display()
        );
        let a = fleet
            .start("a", &format!("[database]\nlease_secs = 60\n{pdq}"))
            .await;
        let b = fleet.start("b", NSFW).await;
        let video = apollo_media::testing::sample_video(dir.path());
        let bytes = std::fs::read(&video).unwrap();
        let path = a.stage(&bytes);

        // A saves its first frame, and is held at saving the second.
        let hold = a.hold_storage(2, |c| matches!(c, Call::AppendSamples(..)));
        let t = a
            .submit(Submission {
                input: Input::Bytes {
                    path: path.clone(),
                    kind: MediaKind::Video,
                },
                run: Run::hash_only(),
                ..Submission::local_file()
            })
            .await
            .id;
        hold.entered("a saves its first frame").await;
        hold.release();
        hold.entered("a saves its second frame").await;
        assert_eq!(
            fleet.store.load_samples(&t, 0, "hash").await.unwrap().len(),
            1
        );

        let id = t.clone();
        let tomb = b
            .on(move |e| async move { e.delete_task(&id).await.unwrap() })
            .await;
        // A still believes it holds the task.
        assert_eq!(a.run_lost(&t), Some(false));
        hold.open();
        a.wait_idle().await;
        wait_until("a removes the upload", || !path.exists()).await;

        let saves: Vec<Call> = fleet
            .log
            .lock()
            .iter()
            .filter(|(_, c)| matches!(c, Call::AppendSamples(..) | Call::Delete(..)))
            .map(|(_, c)| c.clone())
            .collect();
        assert_eq!(
            saves[..3],
            [
                Call::AppendSamples(t.clone(), true),
                Call::Delete(t.clone(), true),
                Call::AppendSamples(t.clone(), false),
            ],
            "{saves:?}"
        );
        assert!(
            saves[2..]
                .iter()
                .all(|c| *c == Call::AppendSamples(t.clone(), false)),
            "no frame is saved after the delete: {saves:?}"
        );
        let samples = fleet.store.load_samples(&t, 0, "hash").await.unwrap();
        let key = a.engine.cache_key("hash").unwrap();
        let cached = fleet
            .store
            .cache_lookup(&blake3_hex(&bytes), "hash", &format!("{key}:video"), 0)
            .await
            .unwrap();
        assert_eq!(
            (samples, cached, fleet.task(&t).await),
            (Vec::new(), None, tomb),
            "after the delete: (frames, cache entry, the tombstone)"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_start_undoes_a_cancel() {
    fleet_test(|fleet| async move {
        let origin = Origin::start();
        let a = fleet.start("a", NSFW).await;
        let b = fleet.start("b", NSFW).await;
        let t = a
            .submit(Submission::image_at(&origin.url("/t.png")))
            .await
            .id;
        let download_a = origin.next("a downloads the input").await;

        // A's lease lapses (A stalls, say) and B takes the task over; it's
        // cancelled before B's start write.
        fleet.db.expire_lease(&t, Duration::from_secs(1)).await;
        let start = b.hold_storage(1, |c| {
            matches!(c, Call::SetTaskState(_, TaskState::Processing, _))
        });
        assert!(b.take(&t, ClaimMode::Expired).await);
        start.entered("b starts its run").await;
        a.cancel(&t).await;
        assert_eq!(fleet.task(&t).await.state, TaskState::Cancelled);
        start.release();
        let download_b = origin
            .next_unless("b runs its copy or gives it up", || b.in_flight() == 0)
            .await;
        let after_b = fleet.task(&t).await;

        download_a.reply(Reply::Garbage);
        a.wait_idle().await;
        fleet.log.settled("a", &t).await;
        if let Some(download) = download_b {
            download.reply(Reply::Garbage);
        }
        b.wait_idle().await;
        fleet.log.settled("b", &t).await;
        let end = fleet.task(&t).await;

        assert_eq!(
            (
                after_b.state,
                after_b.finished_at.is_some(),
                origin.hits(),
                end.state
            ),
            (TaskState::Cancelled, true, 1, TaskState::Cancelled),
            "B's start write put the cancelled task back to work: \
             (state after B's start, finish time kept, downloads, final state)"
        );
    })
    .await;
}
