//! Whether a main can run a task, and what it reads for that.

use std::sync::Arc;
use std::time::Duration;

use apollo_domain::TaskError;
use apollo_domain::place::Place;
use apollo_domain::plan::{Plan, Stage, Step, ValueRef};
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{StepResult, StepState};
use apollo_policy::Policy;
use apollo_storage::Fence;
use apollo_storage::dto::{FreeEnd, Freed, Update};
use apollo_storage::store::Storage;

use super::fixture::{Main, SECOND, Waits, taken_elsewhere};
use crate::live::Live;
use crate::scheduler::Scheduler;
use crate::scheduler::line::Needs;
use crate::scheduler::model_counts::{ModelHold, NoModel};
use crate::scheduler::revision_cache::RevisionCache;
use crate::scheduler::tests::fixture::{
    LONG, NODE, judging, plant_pinned_judge, scheduler, screened_by, stalled, watched_secret,
};
use crate::testing::config::JUDGED;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::plant_judge;
use crate::testing::store::Scratch;

/// A main with the models `vit` and `bert`, `vit` for one task at a time.
struct Judged {
    main: Main,
    live: Arc<Live>,
    scheduler: Scheduler,
    folders: TinyFolders,
}

impl Judged {
    fn new(scratch: &Scratch, slots: u32) -> Self {
        let config = JUDGED.replacen("[models.vit]", "[models.vit]\nmax_pending = 1", 1);
        let (live, folders) = TinyLive::new(&config).into_shared();
        let (store, gate) = stalled(scratch.store(), false);
        let scheduler = scheduler(Arc::clone(&store), &live, &folders, NODE, LONG);
        Self {
            main: Main::of(scheduler.clone(), store, gate, slots),
            live,
            scheduler,
            folders,
        }
    }

    /// Another task holds the only place of `vit`.
    fn fill_vit(&self) -> ModelHold {
        let vit = ["vit".to_string()];
        let hold = self.scheduler.shared.models.hold(&self.live, &vit, &vit);
        hold.unwrap_or_else(|_| panic!("vit is full"))
    }
}

/// Stores a plan with a stage for each of `models`; its revision.
async fn put_stages(store: &dyn Storage, models: &[&str]) -> String {
    let stage = |model: &&str| Stage {
        steps: vec![Step {
            name: model.parse().unwrap(),
            model: model.parse().unwrap(),
            from: ValueRef::Input,
            stop_if: None,
        }],
    };
    let plan = Plan {
        stages: models.iter().map(stage).collect(),
    };
    let revision = models.join("-");
    let bytes = serde_json::to_vec(&plan).unwrap();
    store.put_revision(&revision, &bytes).await.unwrap();
    revision
}

/// Another main ends the step of `model` over the task `id`, and hands it over.
async fn done(store: &dyn Storage, id: &str, unit: Unit, model: &str) {
    taken_elsewhere(store, id).await;
    let name = || model.parse().unwrap();
    let mut result = StepResult::queued(unit, name(), model.parse().unwrap(), ValueRef::Input);
    result.state = StepState::Failed;
    result.error = Some(TaskError::inference("broken"));
    let results: [(Slot, Update); 1] = [(result.slot(), Update::new(&result, None))];
    let written = store.write_batch(id, Fence::Claim(id), &results).await;
    assert!(written.unwrap());
    let freed = Freed::handed_over(Place::Any);
    let end = store.free(id, id, &freed).await.unwrap();
    assert_eq!(end, FreeEnd::Freed);
}

#[tokio::test]
async fn three_thousand_tasks_of_one_plan_cost_one_read_of_the_plan() {
    let scratch = Scratch::sqlite().await;
    let mut judged = Judged::new(&scratch, 1);
    let main = &mut judged.main;
    let revision = put_stages(main.store.as_ref(), &["bert"]).await;
    for n in 0..3000 {
        let task = Waits::new(&format!("t{n:04}")).of(&revision);
        task.put(main.store.as_ref()).await;
    }
    for n in 0..3000 {
        assert_eq!(main.wake_up().await, [format!("t{n:04}")]);
        main.runs.end();
    }
    assert_eq!((main.calls("revision"), main.calls("results")), (1, 0));
    main.assert_all_free();
}

#[tokio::test]
async fn three_thousand_tasks_that_each_need_a_read_hide_nothing_behind_them() {
    for model in ["gone", "vit"] {
        let scratch = Scratch::sqlite().await;
        let mut judged = Judged::new(&scratch, 1);
        let _full = judged.fill_vit();
        let main = &mut judged.main;
        let revision = put_stages(main.store.as_ref(), &[model]).await;
        let behind = put_stages(main.store.as_ref(), &["bert"]).await;
        for n in 0..3000 {
            let task = Waits::new(&format!("t{n:04}")).of(&revision);
            task.put(main.store.as_ref()).await;
        }
        let task = Waits::new("z-behind").of(&behind);
        task.put(main.store.as_ref()).await;

        let mut walks = 1;
        while main.wake_up().await.is_empty() {
            walks += 1;
            assert!(walks <= 50, "{model}: never found");
            tokio::time::pause();
            tokio::time::advance(SECOND).await;
            tokio::time::resume();
        }
        assert_eq!(main.runs.running(), ["z-behind"]);
        assert_eq!(walks, 47, "{model}");
        assert_eq!(main.calls("results"), 3000, "{model}: some were read twice");
        assert_eq!(main.line.remembered(), 3000);
        main.assert_all_free();
    }
}

#[tokio::test]
async fn the_next_stage_decides_and_is_read_again_once_the_task_changed() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut judged = Judged::new(scratch, 1);
        let full = judged.fill_vit();
        let main = &mut judged.main;
        let store = scratch.store();
        for (id, stages) in [
            ("later", &["bert", "vit"][..]),
            ("next", &["vit", "bert"]),
            ("missing", &["gone", "bert"]),
        ] {
            let revision = put_stages(store.as_ref(), stages).await;
            Waits::new(id).of(&revision).put(store.as_ref()).await;
        }
        // `vit` is full, but `later` needs it only in its second stage.
        assert_eq!(main.wake_up().await, ["later"], "{}", scratch.name());
        main.runs.end();
        for _ in 0..2 {
            assert!(main.wake_up().await.is_empty(), "{}", scratch.name());
            assert_eq!(main.calls("results"), 3, "each once");
        }

        // The stage that kept them waiting is done elsewhere.
        for (id, model) in [("next", "vit"), ("missing", "gone")] {
            done(store.as_ref(), id, Unit::Part(0), model).await;
            assert_eq!(main.wake_up().await, [id], "{}", scratch.name());
            main.runs.end();
        }
        assert_eq!(main.calls("results"), 5);
        assert_eq!(main.line.remembered(), 0);

        // The first stage is done, and the second one needs `vit`.
        let revision = put_stages(store.as_ref(), &["bert", "vit"]).await;
        let task = Waits::new("second").of(&revision);
        task.put(store.as_ref()).await;
        done(store.as_ref(), "second", Unit::Part(0), "bert").await;
        assert!(main.wake_up().await.is_empty(), "{}", scratch.name());
        assert_eq!(main.line.remembered(), 1);
        drop(full);
        assert_eq!(main.wake_up().await, ["second"], "{}", scratch.name());
        // Forgotten as it was taken, not by a later check.
        assert_eq!(main.line.remembered(), 0);
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_full_model_passes_work_over_until_a_task_with_it_ends() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut judged = Judged::new(scratch, 4);
        let main = &mut judged.main;
        let vit = put_stages(main.store.as_ref(), &["vit"]).await;
        let bert = put_stages(main.store.as_ref(), &["bert"]).await;
        for (id, revision, secs) in [
            ("v1", &vit, 40),
            ("v2", &vit, 30),
            ("b1", &bert, 20),
            ("b2", &bert, 10),
        ] {
            let task = Waits::new(id).of(revision);
            task.put_ago(scratch, SECOND * secs).await;
        }
        let took = main.wake_up().await;
        assert_eq!(took, ["v1", "b1", "b2"], "{}", scratch.name());
        // The model comes free with the hold, not with the slot.
        let ended = main.runs.end().into_iter();
        let models: Vec<_> = ended.map(|taken| taken.models).collect();
        assert!(main.wake_up().await.is_empty(), "{}", scratch.name());
        drop(models);
        assert_eq!(main.wake_up().await, ["v2"], "{}", scratch.name());
        main.assert_all_free();
        drop(judged.fill_vit());
    })
    .await;
}

#[tokio::test]
async fn a_task_that_can_run_nowhere_is_taken_so_that_its_run_fails_it() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut judged = Judged::new(scratch, 1);
        let main = &mut judged.main;
        let store = main.store.as_ref();
        store.put_revision("broken", b"no plan").await.unwrap();
        for id in ["broken", "unknown"] {
            Waits::new(id).of(id).put(store).await;
        }
        for id in ["broken", "unknown"] {
            assert_eq!(main.wake_up().await, [id], "{}", scratch.name());
            main.runs.end();
        }
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_failed_read_of_what_a_task_needs_passes_only_that_task_over() {
    let scratch = Scratch::sqlite().await;
    let mut judged = Judged::new(&scratch, 1);
    let main = &mut judged.main;
    let bert = put_stages(main.store.as_ref(), &["bert"]).await;
    let other = put_stages(main.store.as_ref(), &["bert", "bert"]).await;
    Waits::new("t1").of(&bert).put(main.store.as_ref()).await;
    Waits::new("t2").of(&other).put(main.store.as_ref()).await;
    main.gate.fail_call("revision", 0, 1);
    assert_eq!(main.wake_up().await, ["t2"]);
    main.runs.end();
    assert_eq!(main.wake_up().await, ["t1"]);
    main.assert_all_free();

    // When every read fails, a walk ends after as many as it may read.
    for n in 0..100 {
        let task = Waits::new(&format!("u{n}")).of(&format!("unread-{n}"));
        task.put(main.store.as_ref()).await;
    }
    let before = main.calls("revision");
    main.gate.fail_call("revision", 0, 1000);
    assert!(main.wake_up().await.is_empty());
    assert_eq!(main.calls("revision") - before, Needs::READS);
    main.assert_all_free();
}

#[tokio::test]
async fn a_failed_read_of_results_counts_once() {
    let scratch = Scratch::sqlite().await;
    let mut judged = Judged::new(&scratch, 1);
    let _full = judged.fill_vit();
    let main = &mut judged.main;
    let vit = put_stages(main.store.as_ref(), &["vit"]).await;
    for n in 0..100 {
        let task = Waits::new(&format!("t{n}")).of(&vit);
        task.put(main.store.as_ref()).await;
    }
    main.gate.fail_call("results", 0, 1000);
    assert!(main.wake_up().await.is_empty());
    assert_eq!(main.calls("results"), Needs::READS);
    main.assert_all_free();
}

#[tokio::test]
async fn tasks_whose_results_cant_be_read_are_read_once_and_hide_nothing() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut judged = Judged::new(scratch, 1);
        let _full = judged.fill_vit();
        let main = &mut judged.main;
        let store = scratch.store();
        let broken = put_stages(store.as_ref(), &["bert", "vit"]).await;
        let behind = put_stages(store.as_ref(), &["bert"]).await;
        // More than one walk reads.
        let tasks = Needs::READS + 6;
        for n in 0..tasks {
            let id = format!("t{n:02}");
            Waits::new(&id).of(&broken).put(store.as_ref()).await;
            done(store.as_ref(), &id, Unit::Part(0), "bert").await;
            scratch.break_results(&id).await;
            // Else each look names it as one that entered lately.
            scratch.expire_lease(&id, LONG).await;
        }
        Waits::new("z-behind").of(&behind).put(store.as_ref()).await;
        assert!(main.wake_up().await.is_empty(), "{}", scratch.name());
        assert_eq!(main.wake_up().await, ["z-behind"], "{}", scratch.name());
        assert_eq!(main.calls("results"), tasks, "{}", scratch.name());
        // Passed over for good, they aren't even asked about again.
        main.runs.end();
        Waits::new("last").of(&behind).put(store.as_ref()).await;
        main.runs.take_asked();
        assert_eq!(main.wake_up().await, ["last"], "{}", scratch.name());
        assert_eq!(main.runs.take_asked(), ["last"], "{}", scratch.name());
        main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn a_judge_task_needs_its_judge_the_accepted_secret_and_the_models_of_its_screens() {
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let mut judged = Judged::new(scratch, 1);
        let store = scratch.store();
        let policy = |models: &[&str]| -> Policy { screened_by(&judged.live, models) };
        let policies = [("ready", policy(&["bert"])), ("screen", policy(&["gone"]))];
        for (id, policy) in &policies {
            plant_pinned_judge(store.as_ref(), id, policy, None).await;
        }
        // Its judge isn't configured here.
        let revision = policies[0].1.revision();
        plant_judge(store.as_ref(), "other", Some("others"), &revision, None).await;
        // Without a secret this main runs no judge.
        assert!(judged.main.wake_up().await.is_empty(), "{}", scratch.name());
        assert_eq!(judged.main.calls("revision"), 0);

        let secret = watched_secret(scratch.store(), "1").await;
        let (counted, gate) = stalled(scratch.store(), false);
        let folders = &judged.folders;
        let with_secret = scheduler(Arc::clone(&counted), &judged.live, folders, NODE, LONG);
        let with_secret = judging(with_secret, secret);
        let mut main = Main::of(with_secret.clone(), counted, gate, 1);
        assert_eq!(main.wake_up().await, ["ready"], "{}", scratch.name());
        main.runs.end();
        for _ in 0..2 {
            assert!(main.wake_up().await.is_empty(), "{}", scratch.name());
        }
        assert_eq!(main.calls("results"), 1);

        // Which screens still count depends on the models here, so a reload
        // reads them again.
        let cache_dir = judged.folders.dir();
        let reloaded = TinyLive::reloaded(&judged.live, cache_dir, |_| {}).unwrap();
        with_secret.set_live(Arc::new(reloaded));
        main.line.bound_drops().drop_all();
        assert!(main.wake_up().await.is_empty(), "{}", scratch.name());
        assert_eq!(main.calls("results"), 2);

        // The screen is done: no model is needed any more.
        done(store.as_ref(), "screen", Unit::Field(0), "gone").await;
        assert_eq!(main.wake_up().await, ["screen"], "{}", scratch.name());
        main.assert_all_free();
        judged.main.assert_all_free();
    })
    .await;
}

#[tokio::test]
async fn the_memory_stays_near_the_number_waiting_while_another_main_takes_the_read_tasks() {
    let scratch = Scratch::sqlite().await;
    let mut judged = Judged::new(&scratch, 1);
    let main = &mut judged.main;
    let store = scratch.store();
    let gone = put_stages(store.as_ref(), &["gone"]).await;
    let bert = put_stages(store.as_ref(), &["bert"]).await;
    let (mut most, mut waiting) = (0, Vec::new());
    for round in 0..60 {
        for n in 0..10 {
            let id = format!("read-{round:02}-{n}");
            Waits::new(&id).of(&gone).put(store.as_ref()).await;
            waiting.push(id);
        }
        // Older work this main can run: no look comes past it, but the one
        // after it was taken.
        let id = format!("ours-{round:02}");
        let task = Waits::new(&id).of(&bert);
        task.put_ago(&scratch, LONG).await;
        assert_eq!(main.wake_up().await, [id]);
        main.runs.end();
        assert!(main.wake_up().await.is_empty());
        most = most.max(main.line.remembered());
        while waiting.len() > 10 {
            taken_elsewhere(store.as_ref(), &waiting.remove(0)).await;
        }
    }
    assert!((10..=40).contains(&most), "{most} remembered");
    assert_eq!(main.calls("results"), 600, "some were read twice");
}

#[tokio::test]
async fn the_memory_of_a_line_that_is_no_longer_asked_empties() {
    let scratch = Scratch::sqlite().await;
    let mut judged = Judged::new(&scratch, 1);
    let main = &mut judged.main;
    let store = scratch.store();
    let gone = put_stages(store.as_ref(), &["gone"]).await;
    main.runs.prefer("gpu", true);
    let ids: Vec<_> = (0..40).map(|n| format!("t{n:02}")).collect();
    for id in &ids {
        let place = Place::Prefer("gpu".parse().unwrap());
        Waits::new(id).at(place).of(&gone).put(store.as_ref()).await;
    }
    main.wake_up().await;
    assert_eq!(main.line.remembered(), 40);
    main.runs.forget_preferred();
    // They end, and even without a free slot the memory is checked.
    for id in &ids {
        assert!(store.delete_task(id).await.unwrap().is_some());
    }
    let _slot = main
        .slots
        .acquire(apollo_domain::task::WorkClass::Interactive)
        .await;
    main.wake_up().await;
    assert_eq!(main.line.remembered(), 40);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    tokio::time::resume();
    main.wake_up().await;
    assert_eq!(main.line.remembered(), 0);
}

#[test]
fn a_task_counts_for_every_model_of_its_plan_until_its_hold_drops() {
    let config = JUDGED.replacen("[models.vit]", "[models.vit]\nmax_pending = 1", 1);
    let (live, folders) = TinyLive::new(&config).into_shared();
    let counts = crate::scheduler::model_counts::ModelCounts::default();
    let models = |models: &[&str]| -> Vec<String> { models.iter().map(|m| (*m).into()).collect() };
    let both = models(&["bert", "vit"]);
    let (bert, vit) = (models(&["bert"]), models(&["vit"]));
    let held = counts.hold(&live, &both, &bert);
    assert!(held.is_ok());
    assert_eq!(counts.hold(&live, &vit, &vit).err(), Some(NoModel::Full));
    let gone = models(&["vit", "gone"]);
    assert_eq!(
        counts.hold(&live, &gone, &gone).err(),
        Some(NoModel::Missing)
    );
    // `bert` has no limit.
    assert!(counts.hold(&live, &bert, &bert).is_ok());
    drop(held);
    assert!(counts.hold(&live, &vit, &vit).is_ok());
    drop(folders);
}

#[test]
fn the_cache_keeps_the_revisions_used_last() {
    let cache = RevisionCache::default();
    let plan = || crate::runner::StoredRevision::Plan(Plan { stages: Vec::new() });
    for n in 0..RevisionCache::SIZE {
        cache.keep(&n.to_string(), plan());
    }
    assert!(cache.get("0").is_some());
    cache.keep("new", plan());
    assert!(cache.get("0").is_some() && cache.get("new").is_some());
    assert!(cache.get("1").is_none());
}
