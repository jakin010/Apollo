//! What the handle admits: the plans and models a submission names, the
//! input each step takes, how much waits, how much of one model runs, the
//! runs `[app].max_concurrent` lets go at once, and a submission whose task
//! is being stored when its caller goes away.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};
use apollo_domain::{Input, MediaKind, TaskState};
use apollo_storage::dto::TaskQuery;

use crate::error::{EngineError, Overload};
use crate::lifecycle::{Engine, Lifecycle};
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::{CLASSIFY, config_in};
use crate::testing::held_create::HeldCreate;
use crate::testing::held_load::{HeldLoad, engine_with_load_hook};
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::store::Scratch;
use crate::testing::{ppm, until, wait_within};

const WAIT: Duration = Duration::from_secs(60);

fn folders() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models, on `scratch`'s database.
fn config(folders: &TinyFolders, scratch: &Scratch, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    config.database = scratch.database();
    config
}

fn models(names: &[&str]) -> PlanChoice {
    PlanChoice::Models(names.iter().map(|name| name.parse().unwrap()).collect())
}

fn submission(plan: PlanChoice, content: Content) -> ClassifySubmission {
    ClassifySubmission {
        plan,
        content,
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: BTreeMap::new(),
        expected_blake3: None,
        expected_size: None,
    }
}

/// `plan` over a tiny image staged as a unary request's `data`.
async fn image(engine: &Engine, plan: PlanChoice) -> ClassifySubmission {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, 1))
        .await
        .unwrap();
    submission(plan, Content::Data(upload))
}

fn query() -> TaskQuery {
    TaskQuery {
        owner: None,
        states: Vec::new(),
        created_after: None,
        created_before: None,
        limit: 10,
        after: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_submission_is_checked_against_the_plans_and_models_it_names() {
    let toml = format!(
        "{CLASSIFY}
        [models.off]
        architecture = \"vit\"
        path = \"{{models}}/vit\"
        id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}
        enabled = false
        "
    );
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let engine = Engine::new(
        Arc::new(config(&folders, &scratch, &toml)),
        scratch.store(),
        None,
    )
    .unwrap();

    let mut ids = Vec::new();
    for plan in [PlanChoice::Named("classify".into()), models(&["vit"])] {
        let submitted = engine.classify(image(&engine, plan).await, None).await;
        ids.push(submitted.unwrap().id);
    }
    for id in &ids {
        let task = engine.wait_for(id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{task:?}");
    }

    let refused = async |plan: PlanChoice| {
        engine
            .classify(image(&engine, plan).await, None)
            .await
            .unwrap_err()
    };
    let unknown = refused(PlanChoice::Named("nope".into())).await;
    assert!(matches!(unknown, EngineError::UnknownPlan(_)), "{unknown}");
    assert_eq!(unknown.to_string(), "plan `nope` is not configured");
    let twice = refused(models(&["vit", "vit"])).await;
    assert!(matches!(twice, EngineError::Incompatible(_)), "{twice}");
    assert!(twice.to_string().contains("listed twice"), "{twice}");
    let unknown = refused(models(&["nope"])).await;
    assert!(matches!(unknown, EngineError::UnknownModel(_)), "{unknown}");
    assert!(unknown.to_string().contains("'nope'"), "{unknown}");
    let disabled = refused(models(&["off"])).await;
    assert!(
        matches!(disabled, EngineError::Incompatible(_)),
        "{disabled}"
    );
    assert!(
        disabled.to_string().contains("model 'off' is disabled"),
        "{disabled}"
    );

    // A video needs a video_strategy on the image model that scans it.
    let video = engine
        .uploads()
        .stage(MediaKind::Video, b"not read".to_vec())
        .await
        .unwrap();
    let error = engine
        .classify(submission(models(&["vit"]), Content::Data(video)), None)
        .await
        .unwrap_err();
    assert!(matches!(error, EngineError::Incompatible(_)), "{error}");
    assert!(
        error.to_string().contains("needs a video_strategy"),
        "{error}"
    );

    // Only the two tasks above were stored.
    assert_eq!(engine.list_tasks(&query()).await.unwrap().tasks.len(), 2);
    let inspect = engine.inspect();
    inspect.idle().await;
    inspect.in_flight_drops_to_zero().await;
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn text_and_image_models_only_take_their_own_input() {
    let toml = format!(
        "[limits]
        max_text = \"10b\"
        {CLASSIFY}
        [models.toxicity]
        architecture = \"bert\"
        path = \"{{models}}/bert\"
        id2label = {{ 0 = \"ok\", 1 = \"toxic\" }}
        "
    );
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let engine = Engine::new(
        Arc::new(config(&folders, &scratch, &toml)),
        scratch.store(),
        None,
    )
    .unwrap();
    let text = |text: &str| Content::Input(Input::Text(text.into()));

    let id = engine
        .classify(submission(models(&["toxicity"]), text("hello")), None)
        .await
        .unwrap()
        .id;
    let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Completed, "{task:?}");

    for (content, model, needle) in [
        (
            text("hello"),
            "vit",
            "model 'vit' is an image model and does not take text input",
        ),
        (
            image(&engine, models(&["toxicity"])).await.content,
            "toxicity",
            "model 'toxicity' is a text model and does not take image input",
        ),
        (
            text("a much longer text"),
            "toxicity",
            "over the 10-byte limit",
        ),
    ] {
        let error = engine
            .classify(submission(models(&[model]), content), None)
            .await
            .unwrap_err();
        assert!(matches!(error, EngineError::Incompatible(_)), "{error}");
        assert!(error.to_string().contains(needle), "{error}");
    }

    let catalog = engine.catalog();
    let toxicity = catalog.iter().find(|m| m.name == "toxicity").unwrap();
    assert_eq!(toxicity.modality, MediaKind::Text);
    engine.inspect().idle().await;
    engine.shutdown().await;
}

/// `limited` (at most 2 tasks) and `vit`, under `[app].max_pending = 4`.
const LIMITED: &str = r#"
    [app]
    max_pending = 4

    [models.limited]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    max_pending = 2
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_model_limit_keeps_that_models_work_waiting_and_refuses_none() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let config = Arc::new(config(&folders, scratch, LIMITED));
        let store = apollo_storage::store::open(&config.database).await.unwrap();
        // Both models' loads wait, so every task stays in flight.
        let (limited, vit) = (HeldLoad::new("limited"), HeldLoad::new("vit"));
        let hook = {
            let (limited, vit) = (limited.hook(), vit.hook());
            move |label: &str| {
                limited(label);
                vit(label);
            }
        };
        let lifecycle = Lifecycle::new();
        lifecycle.serving();
        let engine = engine_with_load_hook(config, store, None, "node".into(), lifecycle, hook);
        engine.recover().await.unwrap();
        let classify = async |names: &[&str]| {
            let submitted = engine.classify(image(&engine, models(names)).await, None);
            submitted.await.map(|submitted| submitted.id)
        };
        let reason = |result: Result<String, EngineError>| match result {
            Err(EngineError::Overloaded { reason, message }) => (reason, message),
            other => panic!("{name}: not refused for load: {other:?}"),
        };

        // Two tasks fill `limited`'s places; the third waits, `vit` still runs.
        let first = classify(&["limited"]).await.unwrap();
        let second = classify(&["limited"]).await.unwrap();
        let third = classify(&["limited"]).await.unwrap();
        let fourth = classify(&["vit"]).await.unwrap();
        // One that runs both models needs a place of both.
        let fifth = classify(&["vit", "limited"]).await.unwrap();
        let inspect = engine.inspect();
        let states = async |ids: [&String; 5]| {
            let mut states = Vec::new();
            for id in ids {
                states.push(inspect.task(id).await.unwrap().state);
            }
            states
        };
        let ids = [&first, &second, &third, &fourth, &fifth];
        let (runs, waits) = (TaskState::Processing, TaskState::Queued);
        let running = [runs, runs, waits, runs, waits];
        assert!(until(async || states(ids).await == running).await, "{name}");

        // What it took from the line is counted out within a second.
        assert!(until(async || engine.status().waiting == 2).await, "{name}");
        let status = engine.status();
        let admitted = |label: &str| {
            let model = status.models.iter().find(|m| m.label == label).unwrap();
            model.admitted
        };
        assert_eq!(
            (status.in_flight, admitted("limited"), admitted("vit")),
            (3, 2, 1),
            "{name}"
        );
        let text = engine.metrics_text().await;
        for line in [
            "apollo_model_items_admitted{model=\"limited\"} 2\n",
            "apollo_submissions_total{outcome=\"accepted\"} 5\n",
        ] {
            assert!(text.contains(line), "{name}: {line:?} in {text}");
        }

        // `[app].max_pending` (4) caps what waits, whatever the model.
        let sixth = classify(&["limited"]).await.unwrap();
        let seventh = classify(&["limited"]).await.unwrap();
        let (overload, _) = reason(classify(&["limited"]).await);
        assert_eq!(overload, Overload::Queue, "{name}");
        let text = engine.metrics_text().await;
        assert!(
            text.contains("apollo_submissions_overloaded_total{reason=\"queue\"} 1\n"),
            "{name}: {text}"
        );

        // A cancelled one makes room for the oldest that waits.
        engine.cancel(&first).await.unwrap();
        let next = async || inspect.task(&third).await.unwrap().state == runs;
        assert!(until(next).await, "{name}");
        assert_eq!(inspect.task(&fifth).await.unwrap().state, waits, "{name}");

        limited.release();
        vit.release();
        let cancelled = engine.wait_for(&first, WAIT).await.unwrap().unwrap();
        assert_eq!(cancelled.state, TaskState::Cancelled, "{name}");
        for id in [second, third, fourth, fifth, sixth, seventh] {
            let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
            assert_eq!(task.state, TaskState::Completed, "{name}");
        }
        inspect.idle().await;
        inspect.in_flight_drops_to_zero().await;
        engine.shutdown().await;
    })
    .await;
}

/// One task runs at a time on the node, whatever its models: `held`, whose
/// loads a test holds, and `vit`.
const ONE_RUN_AT_A_TIME: &str = r#"
    [app]
    max_concurrent = 1

    [models.held]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
    [models.vit]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }
"#;

/// The handle over [`ONE_RUN_AT_A_TIME`] on `scratch`, `held`'s loads
/// waiting for `held`.
async fn one_run_at_a_time(folders: &TinyFolders, scratch: &Scratch, held: &HeldLoad) -> Engine {
    held_engine(folders, scratch, ONE_RUN_AT_A_TIME, [held]).await
}

/// The handle over `toml` on `scratch`, whose loads wait for `held`.
async fn held_engine<const N: usize>(
    folders: &TinyFolders, scratch: &Scratch, toml: &str, held: [&HeldLoad; N],
) -> Engine {
    let config = Arc::new(config(folders, scratch, toml));
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let hooks = held.map(HeldLoad::hook);
    let hook = move |label: &str| hooks.iter().for_each(|hook| hook(label));
    let engine = engine_with_load_hook(config, store, None, "node".into(), lifecycle, hook);
    engine.recover().await.unwrap();
    engine
}

/// A task of `held`, once its run waits at the held load: it holds the
/// node's only run slot.
async fn running_held(engine: &Engine, held: &HeldLoad) -> String {
    let id = engine
        .classify(image(engine, models(&["held"])).await, None)
        .await
        .unwrap()
        .id;
    reached(held).await;
    id
}

/// Waits until a run waits at the held load.
async fn reached(held: &HeldLoad) {
    assert!(
        wait_within(WAIT, || held.held() > 0).await,
        "no run reached the held load"
    );
}

/// Submits a tiny image for `model` as work of `class`; its task's id.
async fn submit(engine: &Engine, model: &str, class: WorkClass) -> Result<String, EngineError> {
    let submission = ClassifySubmission {
        class,
        ..image(engine, models(&[model])).await
    };
    let submitted = engine.classify(submission, None).await?;
    Ok(submitted.id)
}

/// Waits until `n` runs of either class are in line for a run slot.
async fn in_line(engine: &Engine, n: usize) {
    let waiting = || {
        let load = engine.lifecycle().load();
        load.slots_waiting + load.bulk.slots_waiting
    };
    assert!(
        wait_within(WAIT, || waiting() == n).await,
        "{} runs wait for a slot, not {n}",
        waiting()
    );
}

async fn completes(engine: &Engine, id: &str) {
    let task = engine.wait_for(id, WAIT).await.unwrap().unwrap();
    assert_eq!(task.state, TaskState::Completed, "{task:?}");
}

/// The tiny vits `first` and `second`, whose loads a test holds, and `vit`,
/// under the `[app]` keys `app`.
fn three_models(app: &str) -> String {
    let models = ["first", "second", "vit"].map(|name| {
        format!(
            "[models.{name}]\narchitecture = \"vit\"\npath = \"{{models}}/vit\"\n\
             id2label = {{ 0 = \"normal\", 1 = \"nsfw\" }}\n"
        )
    });
    format!("[app]\n{app}\n{}", models.concat())
}

#[tokio::test(flavor = "multi_thread")]
async fn past_max_pending_bulk_only_bulk_work_is_refused_and_0_refuses_none() {
    let folders = folders();
    for (limit, refused) in [(1, true), (0, false)] {
        let scratch = Scratch::sqlite().await;
        let first = HeldLoad::new("first");
        let toml = three_models(&format!("max_pending_bulk = {limit}\nmax_concurrent = 1"));
        let engine = held_engine(&folders, &scratch, &toml, [&first]).await;
        let running = submit(&engine, "first", WorkClass::Bulk).await.unwrap();
        reached(&first).await;
        // What runs doesn't count, what waits does.
        let counted = async || {
            let status = engine.status();
            (status.bulk_in_flight, status.bulk_waiting) == (1, 0)
        };
        assert!(until(counted).await);
        let waiting = submit(&engine, "vit", WorkClass::Bulk).await.unwrap();
        let mut accepted = vec![running, waiting];

        match submit(&engine, "vit", WorkClass::Bulk).await {
            Err(EngineError::Overloaded { reason, message }) => {
                assert!(refused, "{limit}: {message}");
                assert_eq!(reason, Overload::Bulk, "{message}");
                assert!(message.contains("limit 1"), "{message}");
            }
            other => {
                assert!(!refused, "{other:?}");
                accepted.push(other.unwrap());
            }
        }
        let id = submit(&engine, "vit", WorkClass::Interactive).await;
        accepted.push(id.unwrap());

        first.release();
        for id in &accepted {
            completes(&engine, id).await;
        }
        engine.inspect().idle().await;
        engine.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn with_two_places_a_bulk_task_gets_the_next_free_one_while_interactive_work_waits() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let (first, second) = (HeldLoad::new("first"), HeldLoad::new("second"));
    let toml = three_models("max_concurrent = 2");
    let engine = held_engine(&folders, &scratch, &toml, [&first, &second]).await;
    let interactive = async |model: &str| {
        let id = submit(&engine, model, WorkClass::Interactive).await;
        id.unwrap()
    };
    let mut tasks = vec![interactive("first").await, interactive("second").await];
    reached(&first).await;
    reached(&second).await;
    // They can only wait: `second` never loads before the bulk task is done.
    let waiting = [interactive("second").await, interactive("second").await];
    in_line(&engine, 2).await;
    let bulk = submit(&engine, "vit", WorkClass::Bulk).await.unwrap();
    in_line(&engine, 3).await;

    first.release();
    completes(&engine, &bulk).await;

    second.release();
    tasks.extend(waiting);
    for id in &tasks {
        completes(&engine, id).await;
    }
    engine.inspect().idle().await;
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn with_one_place_a_bulk_task_starts_only_once_no_interactive_work_waits() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let (first, second) = (HeldLoad::new("first"), HeldLoad::new("second"));
    let toml = three_models("max_concurrent = 1");
    let engine = held_engine(&folders, &scratch, &toml, [&first, &second]).await;
    let running = submit(&engine, "first", WorkClass::Interactive).await;
    reached(&first).await;
    // The bulk task asks for the place first.
    let bulk = submit(&engine, "vit", WorkClass::Bulk).await.unwrap();
    in_line(&engine, 1).await;
    let next = submit(&engine, "second", WorkClass::Interactive).await;
    in_line(&engine, 2).await;

    first.release();
    reached(&second).await;
    completes(&engine, &running.unwrap()).await;
    let waiting = engine.inspect().task(&bulk).await.unwrap();
    assert_eq!(waiting.state, TaskState::Queued);

    second.release();
    completes(&engine, &next.unwrap()).await;
    completes(&engine, &bulk).await;
    engine.inspect().idle().await;
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn past_max_concurrent_a_task_waits_queued_and_runs_once_the_running_one_ends() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let held = HeldLoad::new("held");
        let engine = one_run_at_a_time(&folders, scratch, &held).await;
        let inspect = engine.inspect();
        let first = running_held(&engine, &held).await;

        // `vit` is free, but the node's only slot is taken.
        let second = engine
            .classify(image(&engine, models(&["vit"])).await, None)
            .await
            .unwrap()
            .id;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            inspect.task(&second).await.unwrap().state,
            TaskState::Queued,
            "{name}"
        );
        assert_eq!(
            inspect.task(&first).await.unwrap().state,
            TaskState::Processing,
            "{name}"
        );
        assert_eq!(inspect.in_flight(), 1, "{name}");

        held.release();
        let first = engine.wait_for(&first, WAIT).await.unwrap().unwrap();
        let second = engine.wait_for(&second, WAIT).await.unwrap().unwrap();
        assert_eq!(first.state, TaskState::Completed, "{name}");
        assert_eq!(second.state, TaskState::Completed, "{name}");
        assert!(second.finished_at >= first.finished_at, "{name}");
        inspect.idle().await;
        inspect.in_flight_drops_to_zero().await;
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_cancelled_while_it_waits_for_a_run_slot_ends_cancelled() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let held = HeldLoad::new("held");
        let engine = one_run_at_a_time(&folders, scratch, &held).await;
        let inspect = engine.inspect();
        let first = running_held(&engine, &held).await;
        let waiting = engine
            .classify(image(&engine, models(&["vit"])).await, None)
            .await
            .unwrap()
            .id;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            inspect.task(&waiting).await.unwrap().state,
            TaskState::Queued,
            "{name}"
        );

        engine.cancel(&waiting).await.unwrap();
        // It ends while the running task still holds the slot.
        let cancelled = engine.wait_for(&waiting, WAIT).await.unwrap().unwrap();
        assert_eq!(cancelled.state, TaskState::Cancelled, "{name}");
        assert_eq!(
            inspect.task(&first).await.unwrap().state,
            TaskState::Processing,
            "{name}"
        );
        assert_eq!(inspect.in_flight(), 1, "{name}");

        held.release();
        let first = engine.wait_for(&first, WAIT).await.unwrap().unwrap();
        assert_eq!(first.state, TaskState::Completed, "{name}");
        // The slot the cancelled task never took is free for the next.
        let next = engine
            .classify(image(&engine, models(&["vit"])).await, None)
            .await
            .unwrap()
            .id;
        let next = engine.wait_for(&next, WAIT).await.unwrap().unwrap();
        assert_eq!(next.state, TaskState::Completed, "{name}");
        inspect.idle().await;
        inspect.in_flight_drops_to_zero().await;
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_submission_dropped_while_its_task_is_stored_still_runs_the_task() {
    let folders = folders();
    Scratch::on_every_backend(async |scratch: &Scratch| {
        let name = scratch.name();
        let config = Arc::new(config(&folders, scratch, CLASSIFY));
        let (held, release) = HeldCreate::new(scratch.store(), false);
        let engine = Engine::new(config, Arc::new(held), None).unwrap();

        // The client gives up while the task is being created.
        let submitted = image(&engine, PlanChoice::Named("classify".into())).await;
        let gave_up =
            tokio::time::timeout(Duration::from_millis(100), engine.classify(submitted, None))
                .await;
        assert!(gave_up.is_err(), "{name}: the create is held");
        assert_eq!(engine.inspect().slots_busy(), 1, "{name}");

        // The create then lands, the task runs to its end, and its slot is
        // free again.
        release.add_permits(1);
        let id = tokio::time::timeout(WAIT, async {
            loop {
                let page = engine.list_tasks(&query()).await.unwrap();
                if let Some(task) = page.tasks.first() {
                    return task.id.clone();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the task is stored");
        let task = engine.wait_for(&id, WAIT).await.unwrap().unwrap();
        assert_eq!(task.state, TaskState::Completed, "{name}");
        let inspect = engine.inspect();
        inspect.idle().await;
        inspect.in_flight_drops_to_zero().await;
        assert_eq!(engine.list_tasks(&query()).await.unwrap().tasks.len(), 1);
        engine.shutdown().await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_cant_be_stored_gives_its_slot_back() {
    let folders = folders();
    let scratch = Scratch::sqlite().await;
    let config = Arc::new(config(&folders, &scratch, CLASSIFY));
    let (failing, release) = HeldCreate::new(scratch.store(), true);
    let engine = Engine::new(config, Arc::new(failing), None).unwrap();
    let plan = || PlanChoice::Named("classify".into());

    release.add_permits(1);
    let error = engine
        .classify(image(&engine, plan()).await, None)
        .await
        .unwrap_err();
    assert!(matches!(error, EngineError::Storage(_)), "{error}");
    assert_eq!(engine.inspect().slots_busy(), 0);

    // Also when the caller went away before the create failed.
    let submitted = image(&engine, plan()).await;
    let gave_up =
        tokio::time::timeout(Duration::from_millis(100), engine.classify(submitted, None)).await;
    assert!(gave_up.is_err());
    let inspect = engine.inspect();
    assert_eq!(inspect.slots_busy(), 1);
    release.add_permits(1);
    assert!(until(async || inspect.slots_busy() == 0).await);
    assert!(engine.list_tasks(&query()).await.unwrap().tasks.is_empty());
    engine.shutdown().await;
}
