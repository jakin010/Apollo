//! Every call a run and its finish make to the database, in order. A list that
//! has to change means that a run asks the database something else.

use std::sync::Arc;
use std::time::Duration;

use apollo_domain::cancel::CancelToken;
use apollo_domain::slot::Unit;
use apollo_domain::task::{StepResult, StepState, Task};
use apollo_domain::value::{Classification, Value};
use apollo_domain::{Input, MediaKind, TaskState};
use apollo_inference::PdqHashIndex;
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use apollo_storage::{Delivery, Fence};

use super::fixture::{
    TOKEN, cached, clip, configured, lease, models_plan, name, planted, ppm, three_stages, upload,
    vit_scan,
};
use super::retry::flaky_image;
use super::run_store::first_is_done;
use crate::admission::Admission;
use crate::judge::SecretWatch;
use crate::runner::{JudgeSecret, RunServices, TaskRun};
use crate::testing::config::JUDGED;
use crate::testing::live::TinyLive;
use crate::testing::stalled::{StallGate, Stalled};
use crate::testing::store::Scratch;
use crate::testing::{plant_judge, secret};

/// Three gated stages of vits (`p`), the text model `bert`, the video model
/// `vit`, and `hash`, whose list is in the database.
fn every_kind() -> String {
    format!(
        "[limits]\nblock_private_ips = false\n{}{}\n\
         [models.bert]\narchitecture = \"bert\"\npath = \"{{models}}/bert\"\n\
         id2label = {{ 0 = \"ok\", 1 = \"toxic\" }}\n\
         [models.hash]\narchitecture = \"pdq\"\nhash_source = \"database\"\nlist = \"known\"\n\
         categories = {{ 1 = \"known\" }}\nmin_quality = 0\n",
        three_stages(0.01),
        vit_scan("max_concurrent = 1", "", ""),
    )
}

/// Runs each of `tasks` on `tiny` and finishes it; the calls of each.
async fn calls(
    store: &dyn Storage, gate: &StallGate, tiny: TinyLive, tasks: Vec<Task>,
) -> Vec<(String, Vec<String>)> {
    let services = RunServices::default();
    let list = services.blocklists().handle("known");
    assert!(list.publish(PdqHashIndex::new(1, "e", Vec::new())));
    let scratch = Scratch::sqlite().await;
    let key = secret("1");
    let every = Duration::from_secs(1);
    let watch = SecretWatch::new(key.id().clone(), scratch.store(), "node", every);
    let judge_secret = JudgeSecret::new(key, Arc::new(watch));
    let (live, folders) = tiny.into_shared();
    let uploads = folders.dir().join("uploads");
    let cancel = CancelToken::new();
    let mut made = Vec::new();
    for task in tasks {
        let before = gate.calls();
        let live = Arc::clone(&live);
        let fence = Fence::Claim(TOKEN);
        let run = TaskRun::new(store, live, &task, fence, &cancel, &uploads, &services)
            .with_judge_secret(Some(&judge_secret));
        let end = run.run(std::future::pending()).await.unwrap();
        let open = Delivery::Open { target: None };
        let finished = run.finish(end, &Admission::default(), open).await;
        assert_eq!(finished.unwrap(), Some(TaskState::Completed), "{}", task.id);
        made.push((task.id.clone(), gate.lines().split_off(before)));
    }
    made
}

/// Fails naming the runs whose calls differ from `expected`, one string of
/// calls per run, parted by commas.
fn assert_calls(made: &[(String, Vec<String>)], expected: &[(&str, &str)]) {
    let made: Vec<(&str, String)> = made
        .iter()
        .map(|(id, calls)| (id.as_str(), calls.join(", ")))
        .collect();
    let expected: Vec<(&str, String)> = expected
        .iter()
        .map(|(id, calls)| (*id, (*calls).to_string()))
        .collect();
    assert_eq!(made, expected);
}

/// The upload `file` of `tiny`, the same image each time. Each task needs its
/// own, as a finish removes it.
fn image(tiny: &TinyLive, file: &str) -> Input {
    upload(tiny, file, &ppm(8, 8, 0), MediaKind::Image)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_calls_of_each_kind_of_run_are_in_the_same_order() {
    let scratch = Scratch::sqlite().await;
    let (stalled, gate) = Stalled::new(scratch.store());
    let store: &dyn Storage = &stalled;
    let tiny = TinyLive::new(&every_kind());
    let gated = configured(&tiny, "p");
    let one = |model: &str| models_plan(&tiny, &[model]);
    let (url, _) = flaky_image(503, 0).await;
    let resumed = planted(store, "resumed", &gated, image(&tiny, "1.ppm")).await;
    first_is_done(store, "resumed", &gated).await;
    let tasks = vec![
        planted(store, "upload", &one("second"), image(&tiny, "2.ppm")).await,
        planted(store, "url", &one("second"), url).await,
        planted(store, "text", &one("bert"), Input::Text("hello".into())).await,
        planted(store, "stop-if", &gated, image(&tiny, "3.ppm")).await,
        resumed,
        planted(store, "list", &one("hash"), image(&tiny, "4.ppm")).await,
    ];

    let made = calls(store, &gate, tiny, tasks).await;

    assert_calls(
        &made,
        &[
            (
                "upload",
                "revision, task_input, results, write_batch second=running, \
                 write_batch second=done, finish_task, task_input",
            ),
            (
                "url",
                "revision, task_input, results, write_batch second=running, \
                 write_batch second=done, finish_task, task_input",
            ),
            (
                "text",
                "revision, task_input, results, write_batch bert=running, \
                 write_batch bert=done, finish_task, task_input",
            ),
            (
                "stop-if",
                "revision, task_input, results, write_batch first=running other=running, \
                 write_batch first=done other=done, write_batch second=skipped third=skipped, \
                 finish_task, task_input",
            ),
            (
                "resumed",
                "revision, task_input, results, write_batch other=running, \
                 write_batch other=done, write_batch second=running, write_batch second=done, \
                 write_batch third=running, write_batch third=done, finish_task, task_input",
            ),
            (
                "list",
                "revision, task_input, results, write_batch hash=running, \
                 write_batch hash=done, finish_task, task_input",
            ),
        ],
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_calls_of_a_run_with_the_content_cache_are_in_the_same_order() {
    let scratch = Scratch::sqlite().await;
    let (stalled, gate) = Stalled::new(scratch.store());
    let store: &dyn Storage = &stalled;
    let tiny = TinyLive::new(&cached(&every_kind()));
    let one = |model: &str| models_plan(&tiny, &[model]);
    let (url, _) = flaky_image(503, 0).await;
    let tasks = vec![
        planted(store, "made", &one("third"), image(&tiny, "7.ppm")).await,
        planted(store, "url-made", &one("second"), url.clone()).await,
        planted(store, "hit", &one("second"), image(&tiny, "8.ppm")).await,
        planted(store, "url-hit", &one("second"), url).await,
        planted(store, "list", &one("hash"), image(&tiny, "9.ppm")).await,
    ];

    let made = calls(store, &gate, tiny, tasks).await;

    assert_calls(
        &made,
        &[
            (
                "made",
                "revision, task_input, results, write_batch third=running, cache_lookup, \
                 write_batch third=done, cache_store, finish_task, task_input",
            ),
            (
                "url-made",
                "revision, task_input, results, url_cache_lookup, write_batch second=running, \
                 cache_lookup, write_batch second=done, cache_store, url_cache_store, \
                 finish_task, task_input",
            ),
            (
                "hit",
                "revision, task_input, results, write_batch second=running, cache_lookup, \
                 write_batch second=done, finish_task, task_input",
            ),
            (
                "url-hit",
                "revision, task_input, results, url_cache_lookup, cache_lookup, \
                 write_batch second=done, finish_task, task_input",
            ),
            (
                "list",
                "revision, task_input, results, write_batch hash=running, \
                 write_batch hash=done, finish_task, task_input",
            ),
        ],
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_calls_of_a_video_run_are_in_the_same_order() {
    if !apollo_media::testing::have_ffmpeg() {
        eprintln!("skipping: ffmpeg not installed");
        return;
    }
    let scratch = Scratch::sqlite().await;
    let (stalled, gate) = Stalled::new(scratch.store());
    let store: &dyn Storage = &stalled;
    let tiny = TinyLive::new(&cached(&every_kind()));
    let plan = models_plan(&tiny, &["vit"]);
    let tasks = vec![planted(store, "video", &plan, clip(&tiny, "a.mp4")).await];

    let made = calls(store, &gate, tiny, tasks).await;

    assert_calls(
        &made,
        &[(
            "video",
            "revision, task_input, results, write_batch vit=running, cache_lookup, \
             load_samples, append_samples, append_samples, append_samples, append_samples, \
             append_samples, append_samples, write_batch vit=done, cache_store, finish_task, \
             task_input",
        )],
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_calls_of_a_judges_run_are_in_the_same_order() {
    let scratch = Scratch::sqlite().await;
    let (stalled, gate) = Stalled::new(scratch.store());
    let store: &dyn Storage = &stalled;
    let tiny = TinyLive::new(&cached(JUDGED));
    let judge = tiny.live.judges.get(&"profiles".parse().unwrap()).unwrap();
    let policy = judge.policy().unwrap();
    let (revision, json) = (policy.revision(), policy.to_json());
    store
        .put_revision(&revision, json.as_bytes())
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for id in ["made", "hit", "stale"] {
        plant_judge(store, id, Some("profiles"), &revision, Some(&lease())).await;
        tasks.push(store.get_task(id).await.unwrap().unwrap());
    }
    // Screened by an earlier run, without a revision of its model.
    let step = policy.screens.step(&name("bert")).unwrap();
    let mut screen = StepResult::queued(
        Unit::Field(0),
        step.name.clone(),
        step.model.clone(),
        step.from.clone(),
    );
    screen.state = StepState::Done;
    screen.value = Some(Value::Classification(Classification::default()));
    let screens = [(screen.slot(), Update::new(&screen, None))];
    let written = store.write_batch("stale", Fence::Claim(TOKEN), &screens);
    assert!(written.await.unwrap());

    let made = calls(store, &gate, tiny, tasks).await;

    assert_calls(
        &made,
        &[
            (
                "made",
                "revision, task_input, results, cache_lookup_many, write_batch bert=done, \
                 cache_store, task_refs, finish_task, task_input",
            ),
            (
                "hit",
                "revision, task_input, results, cache_lookup_many, write_batch bert=done, \
                 task_refs, finish_task, task_input",
            ),
            (
                "stale",
                "revision, task_input, results, clear_results, cache_lookup_many, \
                 write_batch bert=done, task_refs, finish_task, task_input",
            ),
        ],
    );
}
