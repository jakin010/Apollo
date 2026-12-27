//! What a main may do without a word of it: be out of touch with the database,
//! or busy. Neither costs a task.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use apollo_domain::task::WorkClass;
use apollo_domain::{ErrorKind, TaskState};
use apollo_storage::dto::Node;

use super::{
    Hold, Instance, Origin, Reply, SHORT_LEASE, WAIT, scratch_fleet_test,
    shared_scratch_fleet_test, wait_until,
};
use crate::lifecycle::Engine;
use crate::testing::config::{CLASSIFY, WITHOUT_VIT};
use crate::testing::ppm;

/// The plan `classify` on a model that only its main has.
const LOST: &str = r#"
    [models.lost]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.classify.stages]]
    steps = [{ model = "lost" }]
"#;

/// A main's calls of the database, held until [`Outage::end`].
struct Outage {
    lasts: Arc<AtomicBool>,
    held: Hold,
}

impl Outage {
    fn of(main: &Instance<Engine>) -> Self {
        let lasts = Arc::new(AtomicBool::new(true));
        let going_on = Arc::clone(&lasts);
        let held = main.hold_storage(usize::MAX, move |_| going_on.load(Ordering::SeqCst));
        Self { lasts, held }
    }

    /// The calls that still wait go on, and later ones aren't held.
    fn end(self) {
        self.lasts.store(false, Ordering::SeqCst);
        self.held.open();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_outages_longer_than_every_claim_count_no_crash_of_a_run_that_stores_nothing() {
    scratch_fleet_test(async |fleet, scratch| {
        let backend = fleet.backend;
        let origin = Origin::start();
        let toml = format!("{SHORT_LEASE}{CLASSIFY}");
        // Only one process may open a SQLite file.
        let names: &[&'static str] = if fleet.store.several_mains() {
            &["a", "b"]
        } else {
            &["a"]
        };
        let mut mains = Vec::new();
        for who in names {
            let main = fleet.start_node(who, &toml, who).await;
            main.recover().await;
            mains.push(main);
        }
        let url = origin.url("/t.ppm");
        let id = mains[0].classify_url(&url, WorkClass::Interactive).await;
        let id = id.unwrap();
        let mut downloads = vec![origin.next("a downloads the input").await];

        for outage in 1..=3 {
            let case = format!("{backend}, outage {outage}");
            let holder = scratch.lease(&id).await.0.unwrap();
            let outages: Vec<Outage> = mains.iter().map(Outage::of).collect();
            wait_until("the claim has run out", async || {
                !scratch.lease(&id).await.1
            })
            .await;
            for main in &mains {
                let what = format!("{} knows of the outage", main.who);
                let contact = main.engine().inspect().scheduler().contact();
                wait_until(what, async || contact.times(Instant::now()).0.is_none()).await;
            }

            // The main without the task is back first, and looks at once.
            let mut back: Vec<_> = mains.iter().zip(outages).collect();
            back.sort_by_key(|(main, _)| holder.starts_with(&format!("main:{}/", main.who)));
            for (main, outage) in back {
                outage.end();
                main.clean_up().await;
                assert_eq!(scratch.attempts(&id).await, 0, "{case}: {}", main.who);
            }
            wait_until("the task is held again", async || {
                scratch.lease(&id).await.1 && fleet.task(&id).await.state == TaskState::Processing
            })
            .await;
            // On a shared database the run gave its task back.
            while let Some(download) = origin.next_within(Duration::from_millis(50)).await {
                downloads.push(download);
            }
        }

        if !fleet.store.several_mains() {
            assert_eq!(downloads.len(), 1, "{backend}: the run went on");
        }
        let answers = async {
            for download in downloads {
                download.reply(Reply::Body(ppm(8, 8, 1)));
            }
            loop {
                if let Some(download) = origin.next_within(WAIT).await {
                    download.reply(Reply::Body(ppm(8, 8, 1)));
                }
            }
        };
        let finished = async {
            let task = fleet.finished(&id).await;
            for main in &mains {
                main.idle().await;
            }
            task
        };
        let task = tokio::select! {
            task = finished => task,
            () = answers => unreachable!(),
        };
        assert_eq!(task.state, TaskState::Completed, "{backend}: {task:?}");
        assert_eq!((task.error, task.attempts), (None, 0), "{backend}");
        assert_eq!(fleet.log.finishes(&id), 1, "{backend}: finishes");
        assert_eq!(fleet.log.finished(&id).len(), 1, "{backend}: events");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_whose_only_main_with_the_model_is_busy_waits_longer_than_a_main_may_be_silent() {
    const SIX_MINUTES: Duration = Duration::from_secs(6 * 60);
    shared_scratch_fleet_test(async |fleet, scratch| {
        assert!(SIX_MINUTES > Node::GONE_AFTER);
        let origin = Origin::start();
        let one_slot = format!("{SHORT_LEASE}[app]\nmax_concurrent = 1\n");
        let start = async |who: &'static str, plans: &str| {
            let toml = format!("{one_slot}{plans}");
            let main = fleet.start_node(who, &toml, who).await;
            main.recover().await;
            main
        };
        let a = start("a", CLASSIFY).await;
        let b = start("b", WITHOUT_VIT).await;
        // Its model is known to nobody once it is gone.
        let gone = start("gone", LOST).await;
        let submit = async |main: &Instance<Engine>, path: &str| {
            let url = origin.url(path);
            let id = main.classify_url(&url, WorkClass::Interactive).await;
            id.unwrap()
        };
        let first = submit(&a, "/first").await;
        let busy = origin.next("a is busy").await;
        let waits = submit(&a, "/waits").await;
        let cut_off = submit(&gone, "/cut-off").await;
        let _download = origin.next("the other main is busy").await;
        let unknown = submit(&gone, "/unknown").await;
        gone.crash();
        scratch.set_last_seen("gone", SIX_MINUTES).await;
        for id in [&waits, &unknown] {
            scratch.set_queued_at(id, SIX_MINUTES).await;
        }

        let contact = b.engine().inspect().scheduler().contact();
        contact.connected_since(Instant::now() - SIX_MINUTES);
        wait_until("b ended what nobody knows", async || {
            b.clean_up().await;
            fleet.task(&unknown).await.state.is_terminal()
                && fleet.task(&cut_off).await.state.is_terminal()
        })
        .await;
        let error = fleet.task(&unknown).await.error.unwrap();
        assert_eq!(error.kind, ErrorKind::ModelUnavailable, "{error:?}");
        b.clean_up().await;
        assert_eq!(fleet.task(&waits).await.state, TaskState::Queued);
        assert_eq!(fleet.task(&first).await.state, TaskState::Processing);

        busy.reply(Reply::Body(ppm(8, 8, 1)));
        let download = origin.next("a runs the task that waited").await;
        assert_eq!(download.path, "/waits");
        download.reply(Reply::Body(ppm(8, 8, 1)));
        for id in [&first, &waits] {
            let task = fleet.finished(id).await;
            assert_eq!(task.state, TaskState::Completed, "{task:?}");
            assert_eq!((task.error, task.attempts), (None, 0));
        }
        a.idle().await;
        b.idle().await;
        for id in [&first, &waits] {
            assert_eq!(fleet.log.finished(id), [("a", TaskState::Completed)]);
        }
    })
    .await;
}
