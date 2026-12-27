//! Kills while work goes on: no task is lost or finished twice, one that kills
//! its holder ends alone, and one that gets further each time goes on.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::WorkClass;
use apollo_domain::{Input, TaskError, TaskState, Url};

use super::origin::Arrival;
use super::{
    Call, Fleet, Instance, Origin, Reply, SHORT_LEASE, WAIT, scratch_fleet_test,
    shared_scratch_fleet_test, wait_until,
};
use crate::lifecycle::Engine;
use crate::testing::config::CLASSIFY;
use crate::testing::ppm;
use crate::testing::store::Scratch;

/// How many runs a main has going on at most.
const SLOTS: usize = 4;

/// The plan `classify` on a main with [`SLOTS`] slots.
fn four_slots() -> String {
    format!("{SHORT_LEASE}[app]\nmax_concurrent = {SLOTS}\n{CLASSIFY}")
}

/// The plan `classify` for videos: twelve frames, each stored as it is done.
const TWELVE_FRAMES: &str = r#"
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    max_concurrent = 1
    video_strategy = "frames"

    [strategies.frames]
    [[strategies.frames.sampling]]
    step = 1
    method = "uniform"
    count = 12

    [[plans.classify.stages]]
    steps = [{ model = "vit" }]
"#;

/// Starts the main `node` again as `who`. On a shared database it then waits
/// until the clean-up has freed `held`, what its process before held.
async fn start_again(
    fleet: &Fleet, who: &'static str, node: &str, toml: &str, held: &[String],
) -> Instance<Engine> {
    let main = fleet.start_node(who, toml, node).await;
    main.recover().await;
    wait_until(format!("{held:?} are free or ended"), async || {
        main.clean_up().await;
        for id in held {
            let claims = fleet.log.claims(who, id);
            let task = fleet.task(id).await;
            if task.state == TaskState::Processing && claims == 0 {
                return false;
            }
        }
        true
    })
    .await;
    main
}

/// Two hundred downloads. While a main is to be killed, those of its runs wait:
/// what it holds then has stored nothing.
struct Downloads<'a> {
    origin: Origin,
    scratch: &'a Scratch,
    ids: RefCell<Vec<String>>,
    /// The main whose downloads wait.
    held_for: Cell<Option<&'static str>>,
    held: RefCell<BTreeMap<String, Arrival>>,
    /// How often a task's holder was killed.
    kills: RefCell<BTreeMap<String, u32>>,
}

impl<'a> Downloads<'a> {
    fn new(scratch: &'a Scratch) -> Self {
        Self {
            origin: Origin::start(),
            scratch,
            ids: RefCell::default(),
            held_for: Cell::new(None),
            held: RefCell::default(),
            kills: RefCell::default(),
        }
    }

    fn submitted(&self) -> usize {
        self.ids.borrow().len()
    }

    async fn submit(&self, main: &Instance<Engine>) {
        let url = self.origin.url(&format!("/{}", self.submitted()));
        let class = WorkClass::Interactive;
        let id = main.classify_url_with_room(&url, class).await;
        self.ids.borrow_mut().push(id);
    }

    fn kills_of(&self, id: &str) -> u32 {
        self.kills.borrow().get(id).copied().unwrap_or_default()
    }

    /// Answers every download that needn't wait, for as long as it is polled.
    async fn answer(&self) {
        loop {
            let Some(download) = self.origin.next_within(WAIT).await else {
                continue;
            };
            let index: usize = download.path[1..].parse().unwrap();
            // It can come before its submission has answered.
            wait_until("the task is stored", async || self.submitted() > index).await;
            let id = self.ids.borrow()[index].clone();
            let holder = self.scratch.lease(&id).await.0.unwrap_or_default();
            let waits = self.held_for.get().is_some_and(|main| {
                // A third kill would rightly fail it.
                holder.starts_with(&format!("main:{main}/")) && self.kills_of(&id) < 2
            });
            if waits {
                self.held.borrow_mut().insert(id, download);
            } else {
                download.reply(Reply::Body(ppm(8, 8, 1)));
            }
        }
    }

    /// Fills `main` with runs that wait for their download, then kills it. The
    /// tasks it held.
    async fn kill(&self, main: Instance<Engine>, node: &'static str) -> Vec<String> {
        self.held_for.set(Some(node));
        let mut looks = 0;
        wait_until(format!("{node} is full"), async || {
            let (runs, held) = (main.runs(), self.held.borrow().len());
            // One whose holder was killed before runs alone.
            let alone = self.held.borrow().keys().any(|id| self.kills_of(id) > 0);
            if runs == held && (held == SLOTS || alone) {
                return true;
            }
            if looks % 20 == 0 && runs < SLOTS {
                self.submit(&main).await;
            }
            looks += 1;
            false
        })
        .await;
        main.crash();
        self.held_for.set(None);
        let held = self.held.take().into_keys().collect::<Vec<_>>();
        for id in &held {
            *self.kills.borrow_mut().entry(id.clone()).or_default() += 1;
        }
        held
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_hundred_tasks_finish_once_each_while_three_mains_are_killed_in_turn() {
    const TASKS: usize = 200;
    /// The mains in the order of their kills, and who they are afterwards.
    const KILLS: [(usize, &str, &str); 6] = [
        (0, "a", "a2"),
        (1, "b", "b2"),
        (2, "c", "c2"),
        (0, "a", "a3"),
        (1, "b", "b3"),
        (2, "c", "c3"),
    ];
    shared_scratch_fleet_test(async |fleet, scratch| {
        let toml = four_slots();
        let downloads = Downloads::new(scratch);
        let test = async {
            let mut mains = Vec::new();
            for who in ["a", "b", "c"] {
                let main = fleet.start_node(who, &toml, who).await;
                main.recover().await;
                mains.push(Some(main));
            }
            for (round, (index, node, again)) in KILLS.into_iter().enumerate() {
                let main = mains[index].take().unwrap();
                let held = downloads.kill(main, node).await;
                assert!(!held.is_empty());
                let claims = |id: &str| {
                    let log = &fleet.log;
                    log.count(|_, c| matches!(c, Call::Claim(t, Some(_)) if t == id))
                };
                let before: Vec<usize> = held.iter().map(|id| claims(id)).collect();

                let left: Vec<_> = mains.iter().flatten().collect();
                let share = TASKS * (round + 1) / KILLS.len();
                while downloads.submitted() < share {
                    downloads.submit(left[downloads.submitted() % 2]).await;
                }
                wait_until("what it held is taken again", async || {
                    tokio::join!(left[0].clean_up(), left[1].clean_up());
                    let mut held = held.iter().zip(&before);
                    held.all(|(id, before)| claims(id) > *before)
                })
                .await;
                let main = fleet.start_node(again, &toml, node).await;
                main.recover().await;
                mains[index] = Some(main);
            }

            let ids = downloads.ids.borrow().clone();
            assert_eq!(ids.len(), TASKS);
            for id in &ids {
                let task = fleet.finished(id).await;
                assert_eq!(task.state, TaskState::Completed, "{task:?}");
                assert_eq!(task.error, None, "{task:?}");
                assert_eq!(task.attempts, downloads.kills_of(id), "{task:?}");
            }
            for main in mains.iter().flatten() {
                main.idle().await;
            }
            let killed = downloads.kills.borrow().len();
            assert!(killed >= KILLS.len(), "{killed} tasks lost their holder");

            let log = &fleet.log;
            assert!(ids.iter().all(|id| log.finishes(id) == 1), "finishes");
            for id in &ids {
                // A second main that takes a held task leaves one finish and the
                // same `attempts`: only a claim too many shows it.
                let (claims, frees) = log.claims_and_frees(id);
                assert_eq!(claims, frees + 1, "{id} was taken while it was held");
            }
            let events: BTreeSet<&String> = ids
                .iter()
                .filter(|id| {
                    let events = log.finished(id);
                    assert!(events.iter().all(|(_, s)| *s == TaskState::Completed));
                    !events.is_empty()
                })
                .collect();
            assert_eq!(events.len(), TASKS, "FINISHED events");
            let outbox = scratch.dump().await.tables["outbox"].len();
            assert_eq!(outbox, TASKS, "stored events");
        };
        tokio::select! {
            () = test => {}
            () = downloads.answer() => {}
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_that_kills_its_holder_fails_alone_at_the_third_crash_and_the_others_complete() {
    scratch_fleet_test(async |fleet, _| {
        const AGAIN: [&str; 3] = ["a2", "a3", "a4"];
        let backend = fleet.backend;
        let origin = Origin::start();
        let toml = four_slots();
        let mut main = fleet.start_node("a1", &toml, "a").await;
        main.recover().await;
        let mut ids = Vec::new();
        for path in ["/one", "/fatal", "/two", "/three"] {
            let url = origin.url(path);
            let id = main.classify_url(&url, WorkClass::Interactive).await;
            ids.push(id.unwrap());
        }
        let mut downloads = Vec::new();
        for _ in 0..SLOTS {
            downloads.push(origin.next("a run downloads its input").await);
        }

        let mut held = ids.clone();
        for who in AGAIN {
            main.crash();
            main = start_again(fleet, who, "a", &toml, &held).await;
            if who == AGAIN[2] {
                break;
            }
            loop {
                let download = origin.next("a crashed task runs again").await;
                if download.path == "/fatal" {
                    break;
                }
                download.reply(Reply::Body(ppm(8, 8, 1)));
            }
            held = vec![ids[1].clone()];
        }
        let answers = async {
            loop {
                if let Some(download) = origin.next_within(WAIT).await {
                    assert_ne!(download.path, "/fatal", "{backend}: a fourth run");
                    download.reply(Reply::Body(ppm(8, 8, 1)));
                }
            }
        };
        let finished = async {
            for id in &ids {
                fleet.finished(id).await;
            }
            main.idle().await;
        };
        tokio::select! {
            () = finished => {}
            () = answers => {}
        }

        for id in &ids {
            // Each has a counted crash since the first kill.
            for who in AGAIN {
                let beside = fleet.log.beside(who, id);
                assert!(
                    beside.is_empty(),
                    "{backend}: {who} ran {beside:?} beside {id}"
                );
            }
        }
        for id in &ids {
            let task = fleet.task(id).await;
            if *id == ids[1] {
                assert_eq!(task.state, TaskState::Failed, "{backend}: {task:?}");
                let gives_up = "task interrupted by 3 crashes; giving up";
                assert_eq!(task.error, Some(TaskError::internal(gives_up)), "{backend}");
            } else {
                assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
                assert_eq!(task.attempts, 1, "{backend}: {task:?}");
            }
            assert_eq!(fleet.log.finishes(id), 1, "{backend}: finishes");
            assert_eq!(fleet.log.finished(id).len(), 1, "{backend}: events");
        }
        let runs = AGAIN.map(|who| fleet.log.claims(who, &ids[1]));
        assert_eq!(runs, [1, 1, 0], "{backend}: runs of the fatal task");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_video_cut_off_five_times_after_new_frames_completes() {
    const WHO: [&str; 6] = ["a1", "a2", "a3", "a4", "a5", "a6"];
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let video = std::fs::read(apollo_media::testing::sample_video(folder.path())).unwrap();
    scratch_fleet_test(async |fleet, scratch| {
        let backend = fleet.backend;
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{TWELVE_FRAMES}");
        let slot = Slot::Unit {
            unit: Unit::Part(0),
            step: "vit".parse().unwrap(),
        };
        let mut id = String::new();
        for (kills, who) in WHO.into_iter().enumerate() {
            let main = if kills == 0 {
                let main = fleet.start_node(who, &toml, "a").await;
                main.recover().await;
                let source = Url {
                    main: origin.url("/clip.mp4"),
                    fallback: None,
                };
                let input = Input::Video(source);
                id = main.classify_input(input, WorkClass::Bulk).await.unwrap();
                main
            } else {
                start_again(fleet, who, "a", &toml, std::slice::from_ref(&id)).await
            };
            assert_eq!(scratch.attempts(&id).await, 0, "{backend}: {kills} kills");
            // One more frame is stored, and the next one waits.
            let frames = AtomicUsize::new(0);
            let next = main.hold_storage(1, move |c| {
                matches!(c, Call::AppendSamples(..)) && frames.fetch_add(1, Ordering::SeqCst) == 1
            });
            let download = origin.next("the video is downloaded").await;
            download.reply(Reply::Body(video.clone()));
            next.entered("a second frame of this run is done").await;
            let stored = fleet.store.load_samples(&id, &slot).await.unwrap();
            assert_eq!(stored.len(), kills + 1, "{backend}: frames");
            if kills < WHO.len() - 1 {
                main.crash();
                continue;
            }
            next.release();
            let task = fleet.finished(&id).await;
            main.idle().await;
            assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
            assert_eq!((task.error, task.attempts), (None, 0), "{backend}");
            let stored = fleet.store.load_samples(&id, &slot).await.unwrap();
            assert_eq!(stored.len(), 12, "{backend}: frames");
            let written = |c: &Call| *c == Call::AppendSamples(id.clone(), true);
            assert_eq!(
                fleet.log.count(|_, c| written(c)),
                12,
                "{backend}: scanned once"
            );
            assert_eq!(fleet.log.finishes(&id), 1, "{backend}: finishes");
            let events = fleet.log.finished(&id);
            assert_eq!(events, [(who, TaskState::Completed)], "{backend}");
        }
    })
    .await;
}
