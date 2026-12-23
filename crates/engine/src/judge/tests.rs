use std::sync::Arc;
use std::time::Duration;

use apollo_config::{Config, JudgeConfig};
use apollo_domain::model::ModelLabels;
use apollo_domain::{Label, TaskState};
use apollo_inference::PdqHashIndex;
use apollo_inference::testing::{REPO, cache_with, tiny_vit_config};
use apollo_policy::{Compiled, Policy, PolicyFile};
use tokio::time::timeout;
use tracing::Level;

use super::judge::Judge;
use super::{JudgeCell, JudgeState, SecretWatch};
use crate::EngineError;
use crate::blocklist::Blocklists;
use crate::live::{LabelState, Live};
use crate::testing::config::{CLASSIFY, JUDGED, PROFILES_POLICY, policy_with};
use crate::testing::live::TinyLive;
use crate::testing::store::Scratch;
use crate::testing::{Logs, WAIT, secret};

/// Added to [`JUDGED`]: a plan that can stop before `vit` runs.
const STOPPING_PLAN: &str = r#"
    [models.first]
    architecture = "vit"
    path = "{models}/vit"
    id2label = { 0 = "normal", 1 = "nsfw" }

    [[plans.gated.stages]]
    steps = [{ model = "first", stop_if = { labels = [1], threshold = 0.7 } }]
    [[plans.gated.stages]]
    steps = [{ model = "vit" }]
"#;

/// The warning [`PROFILES_POLICY`] has with [`STOPPING_PLAN`].
const PLAN_WARNING: &str = "screens.image.require[0].model: plan `gated` can stop before `vit` \
     runs, on `first`/`nsfw` at 0.7, which triggers nothing in the policy";

/// Added to [`JUDGED`]: a judge with the same policy.
const OTHER_JUDGE: &str = "[judges.other]\npolicy = \"other.toml\"\n";

/// Added to [`JUDGED`]: `pdq` models, on the database lists `zoo`, `abuse` and
/// `spare`, and on a file.
const HASHES: &str = r#"
    [models.hash_a]
    architecture = "pdq"
    hash_source = "database"
    list = "zoo"
    emit_hashes = true
    categories = { 1 = "known" }
    max_distance = 31
    [models.hash_b]
    architecture = "pdq"
    hash_source = "database"
    list = "abuse"
    emit_hashes = true
    categories = { 1 = "known" }
    max_distance = 31
    [models.hash_spare]
    architecture = "pdq"
    hash_source = "database"
    list = "spare"
    categories = { 1 = "known" }
    max_distance = 31
    [models.hash_file]
    architecture = "pdq"
    hash_list = "{models}/pdq.txt"
    emit_hashes = true
    categories = { 1 = "known" }
    max_distance = 31
"#;

/// [`TinyLive::rebuilt`], which must refuse the config: the message of its error.
fn refusal(tiny: &TinyLive, change: impl FnOnce(&mut Config)) -> String {
    match tiny.rebuilt(change) {
        Err(EngineError::Config(message)) => message,
        Err(other) => panic!("not a config error: {other}"),
        Ok(_) => panic!("the config was not refused"),
    }
}

fn judge_config<'a>(config: &'a mut Config, name: &str) -> &'a mut JudgeConfig {
    config.judges.get_mut(name).unwrap()
}

fn judge(live: &Live, name: &str) -> Arc<Judge> {
    live.judges.get(&name.parse().unwrap()).unwrap()
}

/// The state of judge `name` while no blocklist is loaded, under a secret the
/// database accepts.
fn state(live: &Live, name: &str) -> JudgeState {
    judge(live, name).state_with_secret(&Blocklists::default())
}

/// [`PROFILES_POLICY`], whose images also need a result of each of `models`.
fn requiring(models: &[&str]) -> String {
    let models: String = models
        .iter()
        .map(|model| format!(", {{ model = \"{model}\" }}"))
        .collect();
    policy_with(
        "require = [{ model = \"vit\" }]",
        &format!("require = [{{ model = \"vit\" }}{models}]"),
    )
}

/// The snapshot of [`JUDGED`] with [`HASHES`], its judge under `policy`.
fn hashing(tiny: &TinyLive, policy: &str) -> Live {
    tiny.rebuilt(|config| {
        judge_config(config, "profiles").set_policy_text(policy);
    })
    .unwrap()
}

/// Publishes a copy of `list` without entries.
fn load(blocklists: &Blocklists, list: &str) {
    let empty = PdqHashIndex::new(1, "epoch", Vec::new());
    assert!(blocklists.handle(list).publish(empty));
}

/// The revision of `policy` over `config`'s models, compiled apart from the
/// engine.
fn revision(config: &Config, policy: &str) -> String {
    let file: PolicyFile = policy.parse().unwrap();
    match file.compile(&config.model_facts(), None).unwrap() {
        Compiled::Ready(policy) => policy.revision(),
        Compiled::Waiting(models) => panic!("waits for {models:?}"),
    }
}

fn judge_revision(live: &Live, name: &str) -> Option<String> {
    judge(live, name).policy().map(Policy::revision)
}

/// `model` takes its labels from a repo of its own, which nothing has cached.
fn labels_from_repo(config: &mut Config, model: &str) {
    labels_from(config, model, &format!("test/{model}"));
}

fn labels_from(config: &mut Config, model: &str, repo: &str) {
    let model = config.models.get_mut(model).unwrap();
    model.path = None;
    model.id2label = None;
    model.repo = repo.to_string();
}

/// The labels of `model`'s repo (see [`labels_from_repo`]) arrive, as a
/// download or a load gives them.
fn arrive(live: &Live, model: &str, names: &[&str]) {
    let names: Vec<String> = names.iter().map(ToString::to_string).collect();
    let state = LabelState::Known(Label::indexed(&names));
    live.labels
        .set_repo_state(&format!("test/{model}"), "main", &state);
}

fn unavailable(reason: &str) -> JudgeState {
    JudgeState::Unavailable(reason.into())
}

/// The state of `profiles` when `vit` has no label `nsfw`.
fn without_nsfw() -> JudgeState {
    unavailable(
        "profiles.toml: sets[0].labels[0].evidence[0].label: model `vit` has no label `nsfw`",
    )
}

fn warnings(live: &Live, name: &str) -> Vec<String> {
    let judge = judge(live, name);
    judge.warnings().iter().map(ToString::to_string).collect()
}

#[tokio::test]
async fn every_judge_of_the_config_is_ready_with_its_own_policy() {
    let tiny = TinyLive::new(&format!("{JUDGED}{OTHER_JUDGE}"));
    let other = policy_with("severity = 60", "severity = 70");
    let live = tiny
        .rebuilt(|config| {
            judge_config(config, "other").set_policy_text(&other);
        })
        .unwrap();

    for (name, policy) in [("profiles", PROFILES_POLICY), ("other", &other)] {
        assert_eq!(state(&live, name), JudgeState::Ready, "{name}");
        assert_eq!(
            judge_revision(&live, name),
            Some(revision(&live.config, policy)),
            "{name}"
        );
    }
    assert_ne!(
        judge_revision(&live, "profiles"),
        judge_revision(&live, "other")
    );
}

#[tokio::test]
async fn a_config_without_judges_has_none() {
    let tiny = TinyLive::new(CLASSIFY);
    assert!(tiny.live.judges.get(&"profiles".parse().unwrap()).is_none());
}

#[tokio::test]
async fn a_wrong_policy_refuses_the_config_naming_judge_file_and_key() {
    let tiny = TinyLive::new(JUDGED);
    let cases = [
        (
            policy_with(
                "require = [{ model = \"vit\" }]",
                "require = [{ model = \"gone\" }]",
            ),
            "screens.image.require[0].model: model `gone` is not configured",
        ),
        (
            policy_with("label = \"nsfw\"", "label = \"nude\""),
            "sets[0].labels[0].evidence[0].label: model `vit` has no label `nude`",
        ),
        (
            policy_with("severity = 50", "severity = 50\nseverty = 50"),
            "sets[0].labels[0].severty: key `severty` is unknown",
        ),
    ];
    for (policy, problem) in cases {
        let message = refusal(&tiny, |config| {
            judge_config(config, "profiles").set_policy_text(policy);
        });
        assert_eq!(
            message,
            format!("judge `profiles`: profiles.toml: {problem}")
        );
    }
}

#[tokio::test]
async fn every_error_of_a_policy_has_its_own_line() {
    let tiny = TinyLive::new(JUDGED);
    let policy = policy_with("label = \"nsfw\"", "label = \"nude\"")
        .replace("label = \"toxic\"", "label = \"rude\"");
    let message = refusal(&tiny, |config| {
        judge_config(config, "profiles").set_policy_text(policy);
    });
    assert_eq!(
        message.lines().collect::<Vec<_>>(),
        [
            "judge `profiles`: profiles.toml: sets[0].labels[0].evidence[0].label: model `vit` \
             has no label `nude`",
            "profiles.toml: sets[0].labels[1].evidence[0].label: model `bert` has no label `rude`",
        ]
    );
}

#[tokio::test]
async fn a_policy_file_that_was_not_read_refuses_the_config() {
    let tiny = TinyLive::new(JUDGED);
    let message = refusal(&tiny, |config| {
        let unread: Config = JUDGED.parse().unwrap();
        config.judges = unread.judges;
    });
    assert_eq!(
        message,
        "judge `profiles`: policy `profiles.toml` was not read"
    );
}

#[tokio::test]
async fn a_valid_policy_is_refused_when_the_config_that_runs_lacks_its_model() {
    let tiny = TinyLive::new(JUDGED);
    tiny.live.config.validate().unwrap();
    let message = refusal(&tiny, |config| {
        config.models.get_mut("bert").unwrap().enabled = false;
    });
    assert!(
        message.starts_with("judge `profiles`: profiles.toml: screens.text"),
        "{message}"
    );
    assert!(message.contains("`bert`"), "{message}");
}

#[tokio::test]
async fn a_policy_waits_for_labels_from_a_repo_that_are_not_known() {
    let tiny = TinyLive::new(&format!("{JUDGED}{STOPPING_PLAN}"));
    let (logs, _guard) = Logs::capture(Level::WARN);
    let live = tiny
        .rebuilt(|config| labels_from_repo(config, "vit"))
        .unwrap();
    let waiting = judge(&live, "profiles");
    assert_eq!(
        waiting.state_with_secret(&Blocklists::default()),
        JudgeState::Unavailable("the policy waits for the labels of `vit`".into())
    );
    assert!(waiting.policy().is_none());
    assert_eq!(*waiting.file(), PROFILES_POLICY.parse().unwrap());
    // Ready, this policy has one (see the test of the plan's warning).
    assert!(waiting.warnings().is_empty());
    assert!(logs.lines("judge=profiles").is_empty());

    let live = tiny
        .rebuilt(|config| {
            labels_from_repo(config, "vit");
            labels_from_repo(config, "bert");
        })
        .unwrap();
    let JudgeState::Unavailable(reason) = state(&live, "profiles") else {
        panic!("the judge is not unavailable");
    };
    assert!(
        reason.contains("`vit`") && reason.contains("`bert`"),
        "{reason}"
    );
}

#[tokio::test]
async fn labels_from_a_models_folder_are_known_at_once() {
    let tiny = TinyLive::new(JUDGED);
    let folder = tempfile::tempdir().unwrap();
    let vit = tiny.live.config.models["vit"].path.clone().unwrap();
    for entry in std::fs::read_dir(vit).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), folder.path().join(entry.file_name())).unwrap();
    }
    std::fs::write(
        folder.path().join("config.json"),
        tiny_vit_config(r#", "id2label": {"0": "normal", "1": "nsfw"}"#),
    )
    .unwrap();

    let live = tiny
        .rebuilt(|config| {
            let vit = config.models.get_mut("vit").unwrap();
            vit.id2label = None;
            vit.path = Some(folder.path().to_string_lossy().into_owned());
        })
        .unwrap();
    assert_eq!(state(&live, "profiles"), JudgeState::Ready);
}

#[tokio::test]
async fn a_new_snapshot_has_the_limits_and_policy_of_its_config() {
    let tiny = TinyLive::new(JUDGED);
    let policy = policy_with("severity = 50", "severity = 55");
    let live = tiny
        .rebuilt(|config| {
            let judge = judge_config(config, "profiles");
            judge.set_policy_text(&policy);
            judge.max_queued = 7;
            judge.default_deadline_seconds = 60;
            judge.max_deadline_seconds = 120;
        })
        .unwrap();

    let new = judge(&live, "profiles");
    assert_eq!(new.max_queued, 7);
    assert_eq!(new.default_deadline, Duration::from_secs(60));
    assert_eq!(new.max_deadline, Duration::from_secs(120));
    assert_eq!(
        judge_revision(&live, "profiles"),
        Some(revision(&live.config, &policy))
    );
    let old = judge(&tiny.live, "profiles");
    assert_ne!(old.max_queued, 7);
    assert_eq!(
        judge_revision(&tiny.live, "profiles"),
        Some(revision(&live.config, PROFILES_POLICY))
    );
}

#[tokio::test]
async fn a_warning_is_kept_and_logged_once_per_build() {
    let (logs, _guard) = Logs::capture(Level::WARN);
    let tiny = TinyLive::new(&format!("{JUDGED}{STOPPING_PLAN}"));
    assert_eq!(warnings(&tiny.live, "profiles"), [PLAN_WARNING]);
    let lines = logs.lines(PLAN_WARNING);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("judge=profiles"), "{lines:?}");
    assert!(lines[0].contains("file=profiles.toml"), "{lines:?}");

    let live = tiny.rebuilt(|_| {}).unwrap();
    assert_eq!(warnings(&live, "profiles"), [PLAN_WARNING]);
    assert_eq!(logs.lines(PLAN_WARNING).len(), 2);
}

#[tokio::test]
async fn a_policy_without_warnings_logs_none() {
    let (logs, _guard) = Logs::capture(Level::WARN);
    let tiny = TinyLive::new(JUDGED);
    assert!(judge(&tiny.live, "profiles").warnings().is_empty());
    assert!(logs.lines("judge=profiles").is_empty());
}

// Labels from a repo: cached before the start, or arriving later.

#[tokio::test]
async fn labels_cached_before_the_start_check_the_policy_at_once() {
    let tiny = TinyLive::new(JUDGED);
    let cases = [
        (r#"{"0": "normal", "1": "nsfw"}"#, JudgeState::Ready),
        (r#"{"0": "normal", "1": "nude"}"#, without_nsfw()),
    ];
    for (id2label, state) in cases {
        let vit = tiny_vit_config(&format!(r#", "id2label": {id2label}"#));
        let cache = cache_with(&[("config.json", &vit)]);
        let (logs, _guard) = Logs::capture(Level::WARN);
        let live = TinyLive::reloaded(&tiny.live, cache.path(), |config| {
            labels_from(config, "vit", REPO);
        })
        .unwrap();
        let profiles = judge(&live, "profiles");
        assert_eq!(profiles.state_with_secret(&Blocklists::default()), state);
        let ready = state == JudgeState::Ready;
        assert_eq!(profiles.policy().is_some(), ready);
        assert_eq!(logs.lines("judge=profiles").len(), usize::from(!ready));
    }
}

#[tokio::test]
async fn labels_that_arrive_later_check_the_policy_that_waits_for_them() {
    let tiny = TinyLive::new(JUDGED);
    for (names, state) in [
        (["normal", "nsfw"], JudgeState::Ready),
        (["normal", "nude"], without_nsfw()),
    ] {
        let (logs, _guard) = Logs::capture(Level::WARN);
        let live = tiny
            .rebuilt(|config| labels_from_repo(config, "vit"))
            .unwrap();
        let before = judge(&live, "profiles");
        arrive(&live, "vit", &names);

        let profiles = judge(&live, "profiles");
        assert_eq!(profiles.state_with_secret(&Blocklists::default()), state);
        let ready = state == JudgeState::Ready;
        assert_eq!(profiles.policy().is_some(), ready);
        assert_eq!(logs.lines("judge=profiles").len(), usize::from(!ready));
        assert_eq!(
            before.state_with_secret(&Blocklists::default()),
            unavailable("the policy waits for the labels of `vit`")
        );
    }
}

#[tokio::test]
async fn the_revision_is_the_same_whether_labels_are_cached_or_arrive_later() {
    let tiny = TinyLive::new(JUDGED);
    let vit = tiny_vit_config(r#", "id2label": {"0": "normal", "1": "nsfw"}"#);
    let cache = cache_with(&[("config.json", &vit)]);
    let cached = TinyLive::reloaded(&tiny.live, cache.path(), |config| {
        labels_from(config, "vit", REPO);
    })
    .unwrap();
    let late = tiny
        .rebuilt(|config| labels_from_repo(config, "vit"))
        .unwrap();
    assert_eq!(judge_revision(&late, "profiles"), None);
    arrive(&late, "vit", &["normal", "nsfw"]);

    let revision = judge_revision(&cached, "profiles");
    assert!(revision.is_some());
    assert_eq!(judge_revision(&late, "profiles"), revision);
}

#[tokio::test]
async fn a_policy_that_waits_for_two_models_is_ready_after_both_in_either_order() {
    let tiny = TinyLive::new(JUDGED);
    let vit = ("vit", ["normal", "nsfw"]);
    let bert = ("bert", ["ok", "toxic"]);
    for [first, second] in [[vit, bert], [bert, vit]] {
        let live = tiny
            .rebuilt(|config| {
                labels_from_repo(config, "vit");
                labels_from_repo(config, "bert");
            })
            .unwrap();
        arrive(&live, first.0, &first.1);
        assert_eq!(
            state(&live, "profiles"),
            unavailable(&format!(
                "the policy waits for the labels of `{}`",
                second.0
            ))
        );
        arrive(&live, second.0, &second.1);
        assert_eq!(state(&live, "profiles"), JudgeState::Ready);
    }
}

#[tokio::test]
async fn two_models_on_one_repo_get_their_labels_at_once() {
    let tiny = TinyLive::new(JUDGED);
    let live = tiny
        .rebuilt(|config| {
            labels_from(config, "vit", "test/both");
            labels_from(config, "bert", "test/both");
        })
        .unwrap();
    arrive(&live, "both", &["nsfw", "toxic"]);
    assert_eq!(state(&live, "profiles"), JudgeState::Ready);
}

#[tokio::test]
async fn an_arrival_no_policy_waits_for_changes_nothing() {
    let tiny = TinyLive::new(&format!("{JUDGED}{STOPPING_PLAN}"));
    let (logs, _guard) = Logs::capture(Level::WARN);
    let live = tiny
        .rebuilt(|config| {
            labels_from_repo(config, "vit");
            let spare = config.models["vit"].clone();
            config.models.insert("spare".into(), spare);
            labels_from_repo(config, "spare");
        })
        .unwrap();

    let waiting = judge(&live, "profiles");
    arrive(&live, "spare", &["a", "b"]);
    assert!(Arc::ptr_eq(&waiting, &judge(&live, "profiles")));

    arrive(&live, "vit", &["normal", "nsfw"]);
    let ready = judge(&live, "profiles");
    assert_eq!(
        ready.state_with_secret(&Blocklists::default()),
        JudgeState::Ready
    );
    let logged = logs.lines("judge=profiles").len();
    for names in [["normal", "nsfw"], ["normal", "nude"]] {
        arrive(&live, "vit", &names);
        assert!(Arc::ptr_eq(&ready, &judge(&live, "profiles")));
    }
    assert_eq!(logs.lines("judge=profiles").len(), logged);
}

#[tokio::test]
async fn a_policy_made_ready_by_a_late_arrival_has_its_warnings_logged_once() {
    let tiny = TinyLive::new(&format!("{JUDGED}{STOPPING_PLAN}"));
    let (logs, _guard) = Logs::capture(Level::WARN);
    let live = tiny
        .rebuilt(|config| labels_from_repo(config, "vit"))
        .unwrap();
    assert!(logs.lines(PLAN_WARNING).is_empty());
    arrive(&live, "vit", &["normal", "nsfw"]);
    assert_eq!(warnings(&live, "profiles"), [PLAN_WARNING]);
    let lines = logs.lines(PLAN_WARNING);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("judge=profiles"), "{lines:?}");
}

#[tokio::test]
async fn a_warning_about_a_plan_knows_the_labels_cached_before_the_start() {
    let tiny = TinyLive::new(&format!("{JUDGED}{STOPPING_PLAN}"));
    let first = tiny_vit_config(r#", "id2label": {"0": "normal", "1": "nsfw"}"#);
    let cache = cache_with(&[("config.json", &first)]);
    let (logs, _guard) = Logs::capture(Level::WARN);
    let live = TinyLive::reloaded(&tiny.live, cache.path(), |config| {
        labels_from(config, "first", REPO);
    })
    .unwrap();
    assert_eq!(warnings(&live, "profiles"), [PLAN_WARNING]);
    assert_eq!(logs.lines(PLAN_WARNING).len(), 1);
}

#[tokio::test]
async fn a_policy_that_failed_keeps_its_reason_until_a_new_snapshot() {
    let tiny = TinyLive::new(JUDGED);
    let (logs, _guard) = Logs::capture(Level::WARN);
    let live = tiny
        .rebuilt(|config| {
            labels_from_repo(config, "vit");
            labels_from_repo(config, "bert");
        })
        .unwrap();
    arrive(&live, "vit", &["normal", "nude"]);
    assert_eq!(state(&live, "profiles"), without_nsfw());
    arrive(&live, "bert", &["ok", "rude"]);
    arrive(&live, "vit", &["normal", "nsfw"]);
    assert_eq!(state(&live, "profiles"), without_nsfw());
    assert_eq!(logs.lines("judge=profiles").len(), 1);

    let fitting = policy_with("label = \"nsfw\"", "label = \"normal\"")
        .replace("label = \"toxic\"", "label = \"rude\"");
    let live = TinyLive::reloaded(&live, tiny.dir(), |config| {
        judge_config(config, "profiles").set_policy_text(fitting);
    })
    .unwrap();
    assert_eq!(state(&live, "profiles"), JudgeState::Ready);
}

#[tokio::test]
async fn a_failed_check_touches_no_other_judge_and_no_plan() {
    let tiny = TinyLive::new(&format!("{JUDGED}{OTHER_JUDGE}"));
    let live = tiny
        .rebuilt(|config| {
            labels_from_repo(config, "vit");
            let other = policy_with("label = \"nsfw\"", "label = \"normal\"");
            judge_config(config, "other").set_policy_text(other);
        })
        .unwrap();
    arrive(&live, "vit", &["normal", "nude"]);
    assert_eq!(state(&live, "profiles"), without_nsfw());
    assert_eq!(state(&live, "other"), JudgeState::Ready);
    assert!(live.catalog.plan("classify").unwrap().is_ok());
    let models = live.catalog.models();
    let labels = &models.get(&"vit".parse().unwrap()).unwrap().labels;
    assert!(matches!(labels, ModelLabels::Known(labels) if labels[1].name == "nude"));
}

#[tokio::test]
async fn a_reload_after_an_arrival_starts_with_the_labels_and_one_before_it_waits() {
    let tiny = TinyLive::new(JUDGED);
    let waits = unavailable("the policy waits for the labels of `vit`");
    let running = tiny
        .rebuilt(|config| labels_from_repo(config, "vit"))
        .unwrap();

    let before = TinyLive::reloaded(&running, tiny.dir(), |_| {}).unwrap();
    arrive(&running, "vit", &["normal", "nsfw"]);
    assert_eq!(state(&running, "profiles"), JudgeState::Ready);
    assert_eq!(state(&before, "profiles"), waits);
    arrive(&before, "vit", &["normal", "nsfw"]);
    assert_eq!(state(&before, "profiles"), JudgeState::Ready);

    let after = TinyLive::reloaded(&running, tiny.dir(), |_| {}).unwrap();
    assert_eq!(state(&after, "profiles"), JudgeState::Ready);
}

// The database blocklists a policy's models match against.

#[tokio::test]
async fn a_judge_is_ready_once_the_list_it_uses_is_loaded_even_an_empty_one() {
    let tiny = TinyLive::new(&format!("{JUDGED}{HASHES}"));
    let live = hashing(&tiny, &requiring(&["hash_a"]));
    let lists = Blocklists::default();
    let profiles = judge(&live, "profiles");
    let missing = unavailable("blocklist `zoo` isn't loaded");
    assert_eq!(profiles.state_with_secret(&lists), missing);
    load(&lists, "zoo");
    assert_eq!(profiles.state_with_secret(&lists), JudgeState::Ready);

    let _ = lists.handle("zoo").diverge("recreated".into());
    assert_eq!(profiles.state_with_secret(&lists), JudgeState::Ready);

    lists.retain(|list| list != "zoo");
    assert_eq!(profiles.state_with_secret(&lists), missing);
}

#[tokio::test]
async fn the_first_missing_list_by_name_is_named_then_the_next() {
    let tiny = TinyLive::new(&format!("{JUDGED}{HASHES}"));
    for models in [["hash_a", "hash_b"], ["hash_b", "hash_a"]] {
        let live = hashing(&tiny, &requiring(&models));
        let lists = Blocklists::default();
        let profiles = judge(&live, "profiles");
        for list in ["abuse", "zoo"] {
            let missing = unavailable(&format!("blocklist `{list}` isn't loaded"));
            assert_eq!(profiles.state_with_secret(&lists), missing);
            load(&lists, list);
        }
        assert_eq!(profiles.state_with_secret(&lists), JudgeState::Ready);
    }
}

#[tokio::test]
async fn a_list_counts_for_every_use_of_its_model_in_the_policy() {
    let tiny = TinyLive::new(&format!("{JUDGED}{HASHES}"));
    let label = "[[sets.labels]]\nid = \"known\"\nseverity = 90\n\
         evidence = [{ model = \"hash_a\", label = \"known\", trigger = 0.88 }]\n";
    let floor = "floor = { model = \"hash_a\", label = \"known\", min_score = 0.88, \
         min_count = 2 }\n";
    for policy in [
        requiring(&["hash_a"]),
        format!("{PROFILES_POLICY}{label}"),
        format!("{PROFILES_POLICY}{label}{floor}"),
    ] {
        let live = hashing(&tiny, &policy);
        assert_eq!(
            state(&live, "profiles"),
            unavailable("blocklist `zoo` isn't loaded"),
            "{policy}"
        );
    }
}

#[tokio::test]
async fn a_list_in_a_file_and_one_the_policy_does_not_use_do_not_matter() {
    let tiny = TinyLive::new(&format!("{JUDGED}{HASHES}"));
    let live = hashing(&tiny, &requiring(&["hash_file"]));
    assert_eq!(state(&live, "profiles"), JudgeState::Ready);
}

/// How the stored key id compares with the instance's.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stored {
    Unread,
    Another,
    Same,
}

#[tokio::test]
async fn the_state_gives_the_first_reason_that_holds() {
    let tiny = TinyLive::new(&format!("{JUDGED}{HASHES}"));
    let policy = requiring(&["hash_a"]);
    let waits = unavailable("the policy waits for the labels of `vit`");
    let no_list = unavailable("blocklist `zoo` isn't loaded");
    let [ours, theirs] = ["1", "2"].map(secret);
    let unread = unavailable("the subject secret hasn't been compared with the database yet");
    let another = unavailable(&format!(
        "the subject secret (key id `{}`) isn't the one the database remembers (key id `{}`); \
         run `apollo accept-secret` to accept it",
        ours.id().as_str(),
        theirs.id().as_str()
    ));
    let nude = Some(["normal", "nude"]);
    let nsfw = Some(["normal", "nsfw"]);
    // The stored key id, the labels `vit` gets, if any, whether the list is
    // loaded, and the state.
    let cases = [
        (Stored::Unread, nude, false, unread.clone()),
        (Stored::Unread, None, false, unread.clone()),
        (Stored::Unread, nsfw, true, unread),
        (Stored::Another, nude, false, another.clone()),
        (Stored::Another, None, false, another.clone()),
        (Stored::Another, nsfw, false, another.clone()),
        (Stored::Another, nsfw, true, another),
        (Stored::Same, nude, false, without_nsfw()),
        (Stored::Same, nude, true, without_nsfw()),
        (Stored::Same, None, false, waits.clone()),
        (Stored::Same, None, true, waits),
        (Stored::Same, nsfw, false, no_list),
        (Stored::Same, nsfw, true, JudgeState::Ready),
    ];
    for (stored, labels, loaded, expected) in cases {
        let live = tiny
            .rebuilt(|config| {
                judge_config(config, "profiles").set_policy_text(&policy);
                labels_from_repo(config, "vit");
            })
            .unwrap();
        if let Some(labels) = labels {
            arrive(&live, "vit", &labels);
        }
        let lists = Blocklists::default();
        if loaded {
            load(&lists, "zoo");
        }
        let scratch = Scratch::sqlite().await;
        let watch = SecretWatch::new(ours.id().clone(), scratch.store(), "node", WAIT);
        if stored == Stored::Another {
            let store = scratch.store();
            store.replace_secret_id(theirs.id(), "node").await.unwrap();
        }
        if stored != Stored::Unread {
            assert_eq!(watch.refresh().await.unwrap(), stored == Stored::Same);
        }
        let state = judge(&live, "profiles").state(Some(&watch), &lists);
        assert_eq!(
            state, expected,
            "{stored:?}, labels {labels:?}, list loaded: {loaded}"
        );
    }
}

#[tokio::test]
async fn waiting_for_the_secret_ends_once_the_database_is_seen_to_accept_it() {
    let (ours, theirs) = (secret("1"), secret("2"));
    let scratch = Scratch::sqlite().await;
    let store = scratch.store();
    store.replace_secret_id(theirs.id(), "node").await.unwrap();
    let watch = SecretWatch::new(ours.id().clone(), scratch.store(), "node", WAIT);
    let mut waiting = std::pin::pin!(watch.accepted());
    let short = Duration::from_millis(50);

    // Before the first read, and while another secret is accepted.
    assert!(timeout(short, &mut waiting).await.is_err());
    assert!(!watch.refresh().await.unwrap());
    assert!(timeout(short, &mut waiting).await.is_err());

    store.replace_secret_id(ours.id(), "node").await.unwrap();
    assert!(watch.refresh().await.unwrap());
    timeout(WAIT, waiting).await.unwrap();
    timeout(WAIT, watch.accepted()).await.unwrap();
}

#[test]
fn a_finish_counts_as_its_outcome_and_only_an_expired_failure_as_a_miss() {
    for (state, expired, counts) in [
        (TaskState::Completed, false, [1, 0, 0, 0]),
        (TaskState::Failed, false, [0, 1, 0, 0]),
        (TaskState::Failed, true, [0, 1, 0, 1]),
        (TaskState::Cancelled, false, [0, 0, 1, 0]),
        (TaskState::Cancelled, true, [0, 0, 1, 0]),
        (TaskState::Deleted, false, [0; 4]),
    ] {
        let cell = JudgeCell::default();
        cell.count_finish(state, expired);
        let counted = [
            cell.done(),
            cell.failed(),
            cell.cancelled(),
            cell.deadline_misses(),
        ];
        assert_eq!(counted, counts, "{state:?}, {expired}");
    }
}

#[tokio::test]
async fn a_judge_that_stays_keeps_its_counts_and_a_new_one_starts_its_own() {
    let tiny = TinyLive::new(JUDGED);
    let first = judge(&tiny.live, "profiles");
    first.cell.count_finish(TaskState::Failed, true);

    let live = tiny
        .rebuilt(|config| {
            labels_from_repo(config, "vit");
            let policy = policy_with("severity = 50", "severity = 55");
            judge_config(config, "profiles").set_policy_text(policy);
            let other = config.judges["profiles"].clone();
            config.judges.insert("other".into(), other);
        })
        .unwrap();
    let kept = judge(&live, "profiles");
    assert!(Arc::ptr_eq(&kept.cell, &first.cell));
    let other = judge(&live, "other");
    assert!(!Arc::ptr_eq(&other.cell, &first.cell));
    assert_eq!(other.cell.deadline_misses(), 0);

    // Its policy compiled again, it is still the same judge.
    arrive(&live, "vit", &["normal", "nsfw"]);
    let ready = judge(&live, "profiles");
    assert!(!Arc::ptr_eq(&ready, &kept));
    assert!(Arc::ptr_eq(&ready.cell, &first.cell));
    assert_eq!((ready.cell.failed(), ready.cell.deadline_misses()), (1, 1));

    // One that was away starts over.
    let without = TinyLive::reloaded(&live, tiny.dir(), |config| {
        config.judges.remove("profiles");
    })
    .unwrap();
    assert_eq!(without.judges.all().len(), 1);
    let mut profiles = live.config.judges["profiles"].clone();
    profiles.max_queued = 1;
    let back = TinyLive::reloaded(&without, tiny.dir(), |config| {
        config.judges.insert("profiles".into(), profiles);
    })
    .unwrap();
    assert_eq!(judge(&back, "profiles").cell.deadline_misses(), 0);
}
