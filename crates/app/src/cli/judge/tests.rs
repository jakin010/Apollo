use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use apollo_config::{Config, JudgeConfig, PlanConfig};
use apollo_domain::judgement::{
    AbstainReason, Coverage, JudgedLabel, JudgedSet, Judgement, ReviewEntry, ReviewLabel, SetAbout,
    SetKind, UnitRef,
};
use apollo_domain::privacy::SubjectSecret;
use apollo_domain::subject::AttributeValue;
use apollo_domain::task::TaskKind;
use apollo_domain::testing::DocsPage;
use apollo_domain::{MediaKind, TaskState};
use apollo_engine::TaskQuery;
use apollo_engine::lifecycle::Lifecycle;
use apollo_engine::testing::{Stalled, offline_engine_with_secret};
use apollo_inference::testing::{
    REPO, TEXT_VOCAB, add_to_cache, cache_with, text_config, text_weights, tiny_paddleocr_vl_repo,
    tiny_vit_config, tiny_vit_weights,
};
use apollo_policy::testing::FULL_POLICY;

use super::dto::{LineContent, SubjectLine};
use super::try_args::TryArgs;
use super::{LabelMeasure, Measure, TryConfig, TryReport, TryRun};
use crate::Failure;
use crate::cli::scratch::Scratch;

/// In every text, role, key and name of a subject that no output may show.
const MARKER: &str = "s3cret";

/// The database that the config names and no run may touch.
const DATABASE: &str = "configured.db";

const CONFIG: &str = r#"
[app]
device = "cpu"
cache_dir = "{dir}/cache"

[database.sqlite]
path = "{dir}/configured.db"

[models.nsfw]
architecture = "vit"
path = "vit"
id2label = { 0 = "normal", 1 = "nsfw" }
[models.toxic]
architecture = "bert"
path = "bert"
id2label = { 0 = "ok", 1 = "toxic" }
[models.ocr]
architecture = "paddleocr_vl"
path = "ocr"
max_tokens = 6
min_confidence = 0.0
[models.listed]
architecture = "pdq"
hash_source = "database"
list = "known"
categories = { 1 = "known" }
[models.unused]
architecture = "vit"
path = "nowhere"

[judges.profiles]
policy = "policy.toml"
max_queued = 1
[judges.broken]
policy = "missing.toml"
"#;

/// Its triggers are so low that the tiny models reach them.
const POLICY: &str = r#"
on_missing = "fail"
fields = ["bio"]
roles = ["post", "photo"]
[attributes]
followers = "integer"
reply_rate = "number"

[[screens.text.stages]]
steps = [{ model = "toxic" }]
[screens.image]
require = [{ model = "nsfw" }]

[[tiers]]
name = "review"
min_severity = 30

[[sets]]
id = "conduct"
kind = "multi"
about = "content"
[[sets.labels]]
id = "nudity"
severity = 50
review_from = 0.001
evidence = [{ model = "nsfw", label = "nsfw", trigger = 0.002 }]
floor = { model = "nsfw", label = "nsfw", min_score = 0.002 }
[[sets.labels]]
id = "harassment"
severity = 40
review_from = 0.001
evidence = [{ model = "toxic", label = "toxic", trigger = 0.002 }]
[[sets.labels]]
id = "automated"

[[sets]]
id = "account"
kind = "single"
about = "subject"
abstain = { id = "unclear", definition = "There is not enough to tell." }
[[sets.labels]]
id = "business"
"#;

const WITH_IMAGE: &str = r#"{"subject_key": "s3cret", "fields": [{"name": "bio", "text": "a s3cret bio"}], "parts": [{"id": "p1", "role": "post", "text": "hello s3cret"}, {"id": "p2", "role": "photo", "media": "media/s3cret.png"}]}"#;

const TEXT_ONLY: &str = r#"{"fields": [{"name": "bio", "text": "a s3cret bio"}]}"#;

/// A folder with a config, a policy, tiny models and an image.
struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        let home = Self(tempfile::tempdir().unwrap());
        for folder in ["vit", "bert", "ocr", "media", "scratch"] {
            std::fs::create_dir(home.path(folder)).unwrap();
        }
        let config = CONFIG.replace("{dir}", &home.0.path().display().to_string());
        home.write("config.toml", config);
        home.write("policy.toml", POLICY);
        home.write("vit/config.json", tiny_vit_config(""));
        home.write("vit/model.safetensors", tiny_vit_weights(2));
        home.write("vit/preprocessor_config.json", "{}");
        home.write("bert/config.json", text_config(""));
        home.write("bert/model.safetensors", text_weights("bert", 2));
        home.write("bert/vocab.txt", TEXT_VOCAB);
        let mut image = b"P6\n8 8\n255\n".to_vec();
        image.extend((0..8 * 8 * 3).map(|i: u32| (i * 37 + 101) as u8));
        home.write("media/s3cret.png", image);
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        std::fs::write(self.path(name), content).unwrap();
    }

    /// Changes one text of a file.
    fn edit(&self, name: &str, from: &str, to: &str) {
        let text = std::fs::read_to_string(self.path(name)).unwrap();
        assert!(text.contains(from), "{from}");
        self.write(name, text.replacen(from, to, 1));
    }

    fn config(&self) -> Config {
        Config::load_from(&self.path("config.toml")).unwrap()
    }

    /// `--judge profiles` on `lines`.
    fn args(&self, lines: &[&str]) -> TryArgs {
        self.write("subjects.jsonl", lines.join("\n"));
        TryArgs {
            subjects: self.path("subjects.jsonl"),
            judge: Some("profiles".into()),
            policy: None,
            config: None,
        }
    }

    /// Runs `args`: what it returned and wrote. Whatever came of it, the
    /// scratch folder is gone, the configured database was never made and
    /// nothing of a subject was shown.
    async fn run(&self, args: TryArgs) -> (anyhow::Result<()>, String) {
        let scratch = Scratch::create_in(&self.path("scratch"), "judge-try").unwrap();
        let mut out = Vec::new();
        let result = args.judge(&self.config(), scratch, &mut out).await;
        let left = std::fs::read_dir(self.path("scratch")).unwrap().count();
        assert_eq!(left, 0, "the scratch folder is still there");
        assert!(!self.path(DATABASE).exists(), "the database was opened");
        let out = String::from_utf8(out).unwrap();
        assert!(!out.contains(MARKER), "{out}");
        if let Err(error) = &result {
            assert!(!format!("{error:#}").contains(MARKER), "{error:#}");
        }
        (result, out)
    }

    /// The error of a run of `args` that never got to the engine.
    async fn refusal(&self, args: TryArgs) -> String {
        let (result, out) = self.run(args).await;
        assert_eq!(out, "");
        format!("{:#}", result.unwrap_err())
    }

    fn try_config(&self) -> anyhow::Result<TryConfig> {
        let config = self.config();
        let judge = config.judges["profiles"].clone();
        TryConfig::new(&config, "profiles", judge, &self.path("scratch"))
    }

    /// The subjects of `lines` for the judge `profiles`.
    fn read(&self, lines: &[&str]) -> anyhow::Result<Vec<SubjectLine>> {
        let args = self.args(lines);
        SubjectLine::read_file(&args.subjects, &self.try_config()?)
    }
}

/// `text` with every score written as `#`.
fn without_scores(text: &str) -> String {
    let words = text.split(' ').map(|word| {
        let digits = word.trim_end_matches([',', '\n']);
        if digits.starts_with("0.") && digits.len() == 5 {
            word.replace(digits, "#")
        } else {
            word.to_string()
        }
    });
    words.collect::<Vec<_>>().join(" ")
}

fn secret() -> SubjectSecret {
    SubjectSecret::from_file_bytes("1".repeat(32).as_bytes()).unwrap()
}

#[tokio::test]
async fn a_subject_with_an_image_is_judged_without_a_secret_file() {
    let home = Home::new();
    let (result, out) = home.run(home.args(&["", WITH_IMAGE])).await;
    result.unwrap();
    // `on_missing = "fail"` takes only a fresh result of the image, and one
    // unread part would be low coverage.
    let expected = "note: the config names no privacy.subject_key_secret_file, so scores of a \
         language model won't match a server's\n\n\
         line 2:\n  \
           tier: review\n  \
           low coverage: no\n  \
           set `conduct`:\n    \
             `nudity`: #, triggered, floor hit\n    \
             `harassment`: #, triggered\n    \
             `automated`: needs a model\n  \
           set `account`: needs a model\n  \
           review order:\n    \
             1. part `p2`, floor hit, `nudity` # triggered\n";
    let out = without_scores(&out);
    let (judged, rest) = out.split_at(expected.len().min(out.len()));
    assert_eq!(judged, expected);
    let mut rest: Vec<&str> = rest.lines().collect();
    assert_eq!(rest.len(), 2, "{rest:?}");
    rest.sort_by_key(|line| line.contains("part"));
    assert!(rest[0].ends_with(". field `bio`, `harassment` # triggered"));
    assert!(rest[1].ends_with(". part `p1`, `harassment` # triggered"));
}

#[tokio::test]
async fn a_run_leaves_the_old_uploads_of_a_server_alone() {
    let home = Home::new();
    std::fs::create_dir_all(home.path("cache/uploads")).unwrap();
    home.write("cache/uploads/waiting", "bytes");
    let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 3600);
    let upload = std::fs::File::options()
        .write(true)
        .open(home.path("cache/uploads/waiting"))
        .unwrap();
    upload.set_modified(two_hours_ago).unwrap();
    home.run(home.args(&[TEXT_ONLY])).await.0.unwrap();
    assert!(home.path("cache/uploads/waiting").exists());
}

#[tokio::test]
async fn a_policy_file_is_tried_without_a_judge_and_with_a_secret_file_there_is_no_note() {
    let home = Home::new();
    home.edit("config.toml", "[judges.profiles]", "[judges.other]");
    home.edit(
        "config.toml",
        "[app]",
        "[privacy]\nsubject_key_secret_file = \"secret\"\n[app]",
    );
    home.write("secret", "1".repeat(32));
    let args = || TryArgs {
        judge: None,
        policy: Some(home.path("policy.toml")),
        ..home.args(&[TEXT_ONLY])
    };
    let (result, out) = home.run(args()).await;
    result.unwrap();
    assert!(out.starts_with("line 1:\n  tier: review\n"), "{out}");

    std::fs::remove_file(home.path("secret")).unwrap();
    let error = home.refusal(args()).await;
    let named = format!(
        "privacy.subject_key_secret_file `{}`: can't be read: ",
        home.path("secret").display()
    );
    assert!(error.starts_with(&named), "{error}");
}

#[tokio::test]
async fn a_judge_or_policy_that_cannot_be_tried_is_refused_before_the_engine_starts() {
    let home = Home::new();
    let judge = |name: &str| TryArgs {
        judge: Some(name.into()),
        ..home.args(&[TEXT_ONLY])
    };
    let policy = |file: &str| TryArgs {
        judge: None,
        policy: Some(home.path(file)),
        ..home.args(&[TEXT_ONLY])
    };
    let error = home.refusal(judge("nobody")).await;
    assert_eq!(error, "no judge `nobody` in the config");
    let missing = home.path("missing.toml");
    for args in [judge("broken"), policy("missing.toml")] {
        let error = home.refusal(args).await;
        let expected = format!("policy `{}` can't be read: ", missing.display());
        assert!(error.starts_with(&expected), "{error}");
    }

    home.write("typo.toml", POLICY.replace("severity = 50", "sevrity = 50"));
    let error = home.refusal(policy("typo.toml")).await;
    assert!(
        error.contains("typo.toml") && error.contains("sevrity"),
        "{error}"
    );
    home.write(
        "label.toml",
        POLICY.replace("label = \"toxic\"", "label = \"rude\""),
    );
    let (result, out) = home.run(policy("label.toml")).await;
    let error = result.unwrap_err();
    assert_eq!(out, "");
    assert_eq!(Failure::from(&error), Failure::Config);
    let error = format!("{error:#}");
    assert!(
        error.contains("label.toml") && error.contains("model `toxic` has no label `rude`"),
        "{error}"
    );
}

#[tokio::test]
async fn a_model_with_a_blocklist_in_the_database_is_refused_only_when_the_policy_uses_it() {
    let home = Home::new();
    assert!(
        !home
            .try_config()
            .unwrap()
            .config
            .models
            .contains_key("listed")
    );
    home.edit(
        "policy.toml",
        "require = [{ model = \"nsfw\" }]",
        "require = [{ model = \"nsfw\" }, { model = \"listed\" }]",
    );
    let error = home.refusal(home.args(&[TEXT_ONLY])).await;
    assert_eq!(
        error,
        "model `listed` matches against a blocklist in the database, which a try run can't read; \
         use a config for the try run that gives the model `hash_list` with a file of the list"
    );
}

#[test]
fn the_config_of_the_run_keeps_the_judge_and_its_models_only() {
    let home = Home::new();
    home.edit(
        "config.toml",
        "[models.nsfw]",
        "[webhook]\nurl = \"https://hooks.example.com:443\"\n[metrics]\nenabled = true\n\
         [plans.other]\nstages = [{ steps = [{ model = \"unused\" }] }]\n[models.nsfw]",
    );
    let tried = home.try_config().unwrap();
    let config = &tried.config;
    let models: Vec<&String> = config.models.keys().collect();
    assert_eq!(models, ["nsfw", "toxic"]);
    assert_eq!(config.judges.keys().collect::<Vec<_>>(), ["profiles"]);
    assert_eq!(config.plans.keys().collect::<Vec<_>>(), ["image"]);
    assert!(config.webhook.is_none() && !config.metrics.enabled);
    assert_eq!(
        (config.app.max_pending, config.app.max_pending_bulk),
        (0, 0)
    );
    assert_eq!(config.app.max_memory_bytes(), None);
    let database = config.database.sqlite.as_ref().unwrap();
    assert_eq!(Path::new(&database.path), home.path("scratch/try.db"));
    assert!(config.limits.allow_local_files);
    // The run keeps to the judge's limit, so the engine never refuses for it.
    assert_eq!(tried.max_queued, 1);
    assert_eq!(config.judges["profiles"].max_queued, u32::MAX);
    config.validate().unwrap();
}

#[test]
fn text_read_by_two_models_is_read_from_the_media_once() {
    let home = Home::new();
    home.edit(
        "config.toml",
        "[models.unused]",
        "[models.input]\narchitecture = \"bert\"\npath = \"bert\"\n\
         id2label = { 0 = \"ok\", 1 = \"spam\" }\n[models.unused]",
    );
    home.edit(
        "policy.toml",
        "require = [{ model = \"nsfw\" }]",
        "require = [{ model = \"toxic\", from = \"ocr\" }, { model = \"nsfw\" }, \
         { model = \"input\", from = \"ocr\" }]\n\
         [screens.video]\nrequire = [{ model = \"nsfw\" }]",
    );
    let config = home.try_config().unwrap().config;
    let plan = |toml: &str| -> PlanConfig {
        let toml = format!("[plans.p]\n{toml}");
        toml.parse::<Config>().unwrap().plans.remove("p").unwrap()
    };
    assert_eq!(
        config.plans["image"],
        plan(
            r#"stages = [
                { steps = [{ name = "step-1", model = "ocr" }, { name = "step-2", model = "nsfw" }] },
                { steps = [
                    { name = "step-3", model = "toxic", from = "step-1" },
                    { name = "step-4", model = "input", from = "step-1" },
                ] },
            ]"#
        )
    );
    assert_eq!(
        config.plans["video"],
        plan(r#"stages = [{ steps = [{ name = "step-1", model = "nsfw" }] }]"#)
    );
    config.validate().unwrap();
}

#[tokio::test]
async fn text_read_from_an_image_counts_for_the_policy() {
    let home = Home::new();
    for (name, bytes) in tiny_paddleocr_vl_repo() {
        home.write(&format!("ocr/{name}"), bytes);
    }
    home.edit(
        "policy.toml",
        "require = [{ model = \"nsfw\" }]",
        "require = [{ model = \"nsfw\" }, { model = \"toxic\", from = \"ocr\" }]",
    );
    let line = r#"{"parts": [{"id": "p", "role": "photo", "media": "media/s3cret.png"}]}"#;
    let (result, out) = home.run(home.args(&[line])).await;
    result.unwrap();
    // The policy fails a subject that lacks one of the two results.
    assert!(out.contains("low coverage: no\n"), "{out}");
    // Only the text could trigger it: the subject has none of its own.
    let read = out.lines().find(|line| line.contains("`harassment`: "));
    assert!(
        read.is_some_and(|line| line.ends_with(", triggered")),
        "{out}"
    );
}

#[tokio::test]
async fn a_subject_that_is_not_judged_does_not_stop_the_others() {
    let home = Home::new();
    // Its results are missing, and the policy fails a subject for that.
    std::fs::remove_file(home.path("vit/model.safetensors")).unwrap();
    let unknown_role = r#"{"parts": [{"id": "p1", "role": "s3cret", "text": "hello"}]}"#;
    let (result, out) = home
        .run(home.args(&[WITH_IMAGE, TEXT_ONLY, unknown_role, TEXT_ONLY]))
        .await;
    let error = result.unwrap_err();
    assert_eq!(error.to_string(), "2 of 4 subjects were not judged");
    assert_eq!(Failure::from(&error).code(), 1);

    let lines: Vec<&str> = out.lines().filter(|l| l.starts_with("line ")).collect();
    assert_eq!(lines.len(), 4, "{out}");
    assert!(
        lines[0].starts_with("line 1: not judged: ")
            && lines[0].contains("`p2`")
            && lines[0].contains("`nsfw`"),
        "{out}"
    );
    assert_eq!(lines[1], "line 2:");
    assert_eq!(
        lines[2],
        "line 3: not judged: parts[0].role is not a role of judge `profiles`"
    );
    assert_eq!(lines[3], "line 4:");
}

#[tokio::test]
async fn a_judge_task_that_fails_says_why_and_the_next_one_is_judged() {
    let home = Home::new();
    std::fs::remove_file(home.path("bert/model.safetensors")).unwrap();
    let image = r#"{"parts": [{"id": "p", "role": "photo", "media": "media/s3cret.png"}]}"#;
    let (result, out) = home.run(home.args(&[TEXT_ONLY, image])).await;
    let error = result.unwrap_err();
    assert_eq!(error.to_string(), "1 of 2 subjects were not judged");
    assert!(out.contains("line 1: not judged: "), "{out}");
    assert!(out.contains("line 2:\n  tier: review\n"), "{out}");
}

#[tokio::test]
async fn a_cancelled_subject_does_not_stop_the_next_one() {
    let home = Home::new();
    let subjects = home.read(&[TEXT_ONLY, TEXT_ONLY]).unwrap();
    let TryConfig {
        config,
        judge,
        policy,
        ..
    } = home.try_config().unwrap();
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let (stalled, gate) = Stalled::new(store);
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = offline_engine_with_secret(
        Arc::new(config),
        Arc::new(stalled),
        None,
        "n".into(),
        lifecycle,
        Some(secret()),
    )
    .unwrap();
    let run = TryRun::new(engine.clone(), judge, 1);
    run.ready().await.unwrap();

    // The first subject's results wait to be stored until it is cancelled.
    gate.hold_call("write_batch");
    let cancel = async {
        let query = TaskQuery {
            owner: None,
            states: vec![TaskState::Processing],
            created_after: None,
            created_before: None,
            limit: 10,
            after: None,
        };
        for _ in 0..1000 {
            let page = engine.list_tasks(&query).await.unwrap();
            if let Some(read) = page.tasks.first() {
                assert_eq!(read.kind, TaskKind::Judge);
                engine.cancel(&read.id).await.unwrap();
                gate.release_call();
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the first subject never ran");
    };
    let mut out = Vec::new();
    let mut measure = Measure::new(&policy, &subjects);
    let judging = run.judge_all(subjects, &mut measure, &mut out);
    let (failed, ()) = tokio::join!(judging, cancel);
    assert_eq!(failed.unwrap(), 1);
    let out = String::from_utf8(out).unwrap();
    let judged = out.strip_prefix("line 1: not judged: the judge task was cancelled\n");
    assert!(
        judged.is_some_and(|rest| rest.starts_with("line 2:\n  tier: review\n")),
        "{out}"
    );
    run.end().await;
}

#[tokio::test]
async fn a_judge_that_waits_for_labels_gets_them_by_loading_the_model() {
    let home = Home::new();
    let cache = cache_with(&[]);
    home.edit(
        "config.toml",
        "path = \"vit\"\nid2label = { 0 = \"normal\", 1 = \"nsfw\" }",
        &format!("repo = \"{REPO}\""),
    );
    let mut tried = home.try_config().unwrap();
    tried.config.app.cache_dir = Some(cache.path().display().to_string());
    let store = apollo_storage::store::open(&tried.config.database)
        .await
        .unwrap();
    let lifecycle = Lifecycle::new();
    lifecycle.serving();
    let engine = offline_engine_with_secret(
        Arc::new(tried.config),
        store,
        None,
        "n".into(),
        lifecycle,
        Some(secret()),
    )
    .unwrap();
    let judge = || engine.status().judges.remove(0);
    assert_eq!(judge().policy_revision, None, "it waits for the labels");
    add_to_cache(
        cache.path(),
        &[
            (
                "config.json",
                &tiny_vit_config(r#", "id2label": {"0": "normal", "1": "nsfw"}"#),
            ),
            ("model.safetensors", &tiny_vit_weights(2)),
            ("preprocessor_config.json", b"{}"),
        ],
    );
    let run = TryRun::new(engine.clone(), tried.judge, 1);
    run.ready().await.unwrap();
    assert!(judge().policy_revision.is_some());
    run.end().await;
}

#[test]
fn a_line_is_read_as_a_judge_request_has_it() {
    let home = Home::new();
    let line = r#"{
        "subject_key": null, "request_id": "",
        "attributes": {"followers": 3, "reply_rate": 3, "other": 0.5, "on": true, "in": "ch"},
        "parts": [
            {"id": "a", "role": "post", "created_at": 1999, "text": ""},
            {"id": "b", "role": "photo", "parent_id": "a", "created_at": -1, "media": "media/s3cret.png"}
        ]}"#
    .replace('\n', " ");
    let subjects = home
        .read(&["", &line, "  ", r#"{"request_id": "r"}"#])
        .unwrap();
    let numbers: Vec<usize> = subjects.iter().map(|subject| subject.number).collect();
    assert_eq!(numbers, [2, 4]);
    let default = "line-2".to_string().try_into().unwrap();
    assert!(subjects[0].subject_key == default);
    let ids = subjects.iter().map(|subject| subject.request_id.as_deref());
    assert_eq!(ids.collect::<Vec<_>>(), [None, Some("r")]);

    let expected = BTreeMap::from([
        ("followers".to_string(), AttributeValue::Integer(3)),
        ("reply_rate".into(), AttributeValue::Number(3.0)),
        ("other".into(), AttributeValue::Number(0.5)),
        ("on".into(), AttributeValue::Boolean(true)),
        ("in".into(), AttributeValue::Text("ch".into())),
    ]);
    assert_eq!(subjects[0].attributes, expected);
    let [a, b] = &subjects[0].parts[..] else {
        panic!("not two parts");
    };
    assert_eq!((a.created_at, b.created_at), (Some(1), Some(-1)));
    assert!(matches!(&a.content, LineContent::Text(text) if text.is_empty()));
    assert_eq!(b.parent.as_ref(), Some(&a.id));
    let image = home.path("media/s3cret.png").canonicalize().unwrap();
    assert!(matches!(
        &b.content,
        LineContent::Media { path, kind: MediaKind::Image } if *path == image
    ));
}

#[tokio::test]
async fn a_bad_line_stops_the_run_and_names_the_line_and_the_key() {
    let home = Home::new();
    home.write("media/s3cret.txt", "hello");
    home.write("media/s3cret.mp4", "");
    std::fs::create_dir(home.path("media/folder.png")).unwrap();
    let part = |keys: &str| format!(r#"{{"parts": [{{"id": "s3cret", "role": "post", {keys}}}]}}"#);
    for (line, problem) in [
        ("{\"s3cret\"", "not valid JSON at column 9".to_string()),
        ("[\"s3cret\"]", "the line must be a JSON object".into()),
        (
            r#"{"s3cret": 1}"#,
            "the line has an unknown key; it takes `subject_key`, `fields`, `parts`, \
             `attributes`, `request_id`, `expected`"
                .into(),
        ),
        (
            r#"{"judge": "s3cret"}"#,
            "`judge` isn't taken: the command names the judge".into(),
        ),
        (
            r#"{"subject_key": 7}"#,
            "`subject_key` must be a text".into(),
        ),
        (
            r#"{"subject_key": ""}"#,
            "`subject_key` has 0 bytes, and needs 1 to 256".into(),
        ),
        (
            r#"{"request_id": ["s3cret"]}"#,
            "`request_id` must be a text".into(),
        ),
        (r#"{"fields": "s3cret"}"#, "`fields` must be a list".into()),
        (
            r#"{"fields": ["s3cret"]}"#,
            "`fields[0]` must be a JSON object".into(),
        ),
        (
            r#"{"fields": [{"name": "bio", "text": "a"}, {"name": "bio"}]}"#,
            "`fields[1].text` is missing".into(),
        ),
        (
            r#"{"fields": [{"name": "s3cret name", "text": "a"}]}"#,
            "`fields[0].name` is no field name: use 1 to 64 letters, digits, `.`, `_` or `-`"
                .into(),
        ),
        (
            r#"{"attributes": ["s3cret"]}"#,
            "`attributes` must be an object".into(),
        ),
        (
            r#"{"attributes": {"s3cret": null, "a": 1}}"#,
            "`attributes[1]` (in key order) must be a text, number or boolean".into(),
        ),
        (
            r#"{"parts": [{"id": "s3cret\n", "role": "post", "text": "a"}]}"#,
            "`parts[0].id`: part id is invalid: use 1 to 128 bytes without control characters"
                .into(),
        ),
        (
            r#"{"parts": [{"id": "s3cret", "text": "a"}]}"#,
            "`parts[0].role` is missing".into(),
        ),
        (
            &part(r#""text": "a", "parent_id": "s3cret\n""#),
            "`parts[0].parent_id`: part id is invalid: use 1 to 128 bytes without control \
             characters"
                .into(),
        ),
        (
            &part(r#""text": "a", "created_at": "s3cret""#),
            "`parts[0].created_at` must be a whole number, in Unix milliseconds".into(),
        ),
        (
            &part(r#""text": "s3cret", "s3cret": 1"#),
            "`parts[0]` has an unknown key; it takes `id`, `role`, `parent_id`, `created_at`, \
             `text`, `media`"
                .into(),
        ),
        (
            &part(r#""task_ref": "s3cret""#),
            "`parts[0].task_ref` isn't taken: a try run has no tasks; name the file in `media`"
                .into(),
        ),
        (
            &part(r#""text": "s3cret", "media": "media/s3cret.png""#),
            "`parts[0]` has both `text` and `media`; it takes one".into(),
        ),
        (
            &part(r#""text": null"#),
            "`parts[0]` has no `text` or `media`".into(),
        ),
        (
            &part(r#""media": "media/s3cret.txt""#),
            "`parts[0].media` names a text file; give its text as `text`".into(),
        ),
        (
            &part(r#""media": "media/s3cret""#),
            "`parts[0].media` has no file extension of an image or a video".into(),
        ),
        (
            &part(r#""media": "media/s3cret.mp4""#),
            "`parts[0].media` names a file of kind `video`, for which the policy has no \
             `screens.video.require`"
                .into(),
        ),
        (
            &part(r#""media": "s3cret.png""#),
            "`parts[0].media` can't be opened: No such file or directory (os error 2)".into(),
        ),
        (
            &part(r#""media": "media/folder.png""#),
            "`parts[0].media` names no file".into(),
        ),
    ] {
        let args = home.args(&[TEXT_ONLY, "", line]);
        let file = args.subjects.display().to_string();
        assert_eq!(
            home.refusal(args).await,
            format!("{file}: line 3: {problem}")
        );
    }
    let twice = r#"{"request_id": "s3cret"}"#;
    let args = home.args(&[TEXT_ONLY, twice, TEXT_ONLY, twice]);
    let file = args.subjects.display().to_string();
    assert_eq!(
        home.refusal(args).await,
        format!("{file}: line 4: `request_id` is that of line 2")
    );
    let args = home.args(&["", " "]);
    let file = args.subjects.display().to_string();
    assert_eq!(
        home.refusal(args).await,
        format!("{file} holds no subjects")
    );
}

#[tokio::test]
async fn a_wrong_expected_answer_stops_the_run_and_names_the_line_the_set_and_the_label() {
    let home = Home::new();
    for (expected, problem) in [
        (r#"["nudity"]"#, "`expected` must be an object"),
        (
            r#"{"behaviour": ["nudity"]}"#,
            "`expected`: the policy has no set `behaviour`",
        ),
        (
            r#"{"conduct": ["nudity", "rude"]}"#,
            "`expected`: set `conduct` has no label `rude`",
        ),
        (
            r#"{"account": "rude"}"#,
            "`expected`: set `account` has no label `rude`",
        ),
        // The label of another set.
        (
            r#"{"account": "nudity"}"#,
            "`expected`: set `account` has no label `nudity`",
        ),
        (
            r#"{"conduct": "nudity"}"#,
            "`expected`: set `conduct` is a multi set and takes a list of labels, not `nudity` \
             alone",
        ),
        (
            r#"{"conduct": null}"#,
            "`expected`: set `conduct` is a multi set and takes a list of labels",
        ),
        (
            r#"{"conduct": ["nudity", 1]}"#,
            "`expected`: set `conduct` has a label that isn't a text",
        ),
        (
            r#"{"account": ["business", "unclear"]}"#,
            "`expected`: set `account` is a single set and takes one label, not a list \
             (`business`, `unclear`)",
        ),
        (
            r#"{"account": 1}"#,
            "`expected`: set `account` is a single set and takes one label, as a text",
        ),
    ] {
        let args = home.args(&[TEXT_ONLY, &format!(r#"{{"expected": {expected}}}"#)]);
        let file = args.subjects.display().to_string();
        assert_eq!(
            home.refusal(args).await,
            format!("{file}: line 2: {problem}")
        );
    }
    let right = r#"{"expected": {"conduct": [], "account": "unclear"}}"#;
    let subjects = home.read(&[right, r#"{"expected": null}"#]).unwrap();
    let expected = BTreeMap::from([
        ("conduct".to_string(), BTreeSet::new()),
        ("account".into(), BTreeSet::from(["unclear".to_string()])),
    ]);
    assert_eq!(subjects[0].expected, expected);
    assert!(subjects[1].expected.is_empty());
}

/// The curve's table: `low` holds up to the threshold 0.5, `high` above it.
fn table(low: &str, high: &str) -> String {
    let head = "      threshold  precision  recall  F1     FPR    TP / FP / FN / TN\n";
    let rows = (1..=19).map(|step| {
        let threshold = (f64::from(step * 5) / 100.0).to_string();
        let rates = if step <= 10 { low } else { high };
        format!("      {threshold:<9}  {rates}\n")
    });
    let lines: Vec<String> = [head.to_string()].into_iter().chain(rows).collect();
    lines.concat()
}

#[tokio::test]
async fn known_answers_give_precision_recall_and_missed_floors() {
    let home = Home::new();
    home.edit(
        "policy.toml",
        "evidence = [{ model = \"toxic\", label = \"toxic\", trigger = 0.002 }]\n",
        "evidence = [{ model = \"toxic\", label = \"toxic\", trigger = 0.002 }]\n\
         floor = { model = \"toxic\", label = \"toxic\", min_score = 0.9 }\n\
         [[sets.labels]]\nid = \"spam\"\nseverity = 10\nreview_from = 0.001\n\
         evidence = [{ model = \"toxic\", label = \"toxic\", trigger = 0.9 }]\n",
    );
    let line = |subject: &str, expected: &str| {
        let subject = subject.strip_suffix('}').unwrap();
        format!(r#"{subject}, "expected": {expected}}}"#)
    };
    let unknown_role = r#"{"parts": [{"id": "p1", "role": "s3cret", "text": "hello"}]}"#;
    let lines = [
        line(
            WITH_IMAGE,
            r#"{"conduct": ["nudity", "harassment", "spam"]}"#,
        ),
        line(TEXT_ONLY, r#"{"conduct": [], "account": "business"}"#),
        line(TEXT_ONLY, r#"{"conduct": ["harassment"]}"#),
        TEXT_ONLY.to_string(),
        line(unknown_role, r#"{"conduct": ["nudity", "harassment"]}"#),
    ];
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let (result, out) = home.run(home.args(&lines)).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        "1 of 5 subjects were not judged"
    );
    // The tiny models score every image and every text about 0.51: above 0.5,
    // below 0.55. Lines 1 to 3 are measured; line 5 fails and is no miss.
    //
    // `nudity` is read from line 1's image alone, is expected there, and its
    // floor (0.002) fires.
    //
    // `harassment` triggers (0.002) on all three and is expected on 1 and 3:
    // precision 2/3, recall 2/2, F1 2 * 2/3 * 1 / (5/3) = 0.8. Its floor (0.9)
    // never fires, so 1 and 3 miss it.
    //
    // `spam` never triggers (0.9) and is expected on 1: no precision, recall
    // 0/1. The curve finds it up to 0.5, with 2 and 3 as false positives:
    // precision 1/3, recall 1/1, F1 2 * 1/3 * 1 / (4/3) = 0.5. It has no floor.
    let expected = [
        "\nexpected answers: 3 of 5 subjects measured, 1 not judged, 1 without expected answers\n",
        "  set `conduct`:\n",
        "    `nudity`: 1 measured, 2 left out (no signal)\n",
        "      at the policy's thresholds: precision 1.000, recall 1.000, TP / FP / FN 1 / 0 / 0\n",
        &table(
            "1.000      1.000   1.000  -      1 / 0 / 0 / 0",
            "-          0.000   -      -      0 / 0 / 1 / 0",
        ),
        "    `harassment`: 3 measured\n",
        "      at the policy's thresholds: precision 0.667, recall 1.000, TP / FP / FN 2 / 1 / 0\n",
        &table(
            "0.667      1.000   0.800  1.000  2 / 1 / 0 / 0",
            "-          0.000   -      0.000  0 / 0 / 2 / 1",
        ),
        "      floor missed: line 1, line 3\n",
        "    `spam`: 3 measured\n",
        "      at the policy's thresholds: precision -, recall 0.000, TP / FP / FN 0 / 0 / 1\n",
        &table(
            "0.333      1.000   0.500  1.000  1 / 2 / 0 / 0",
            "-          0.000   -      0.000  0 / 0 / 1 / 2",
        ),
        "    `automated`: needs a model (3 left out)\n",
        "  set `account`: needs a model (1 left out)\n",
    ]
    .concat();
    let measured = out.find("\nexpected answers: ").unwrap();
    assert_eq!(&out[measured..], expected);
}

#[tokio::test]
async fn lines_that_expect_nothing_print_no_measure() {
    let home = Home::new();
    let empty = TEXT_ONLY.replacen('{', r#"{"expected": {}, "#, 1);
    let (result, out) = home.run(home.args(&[TEXT_ONLY, &empty])).await;
    result.unwrap();
    let last = out.lines().last().unwrap();
    assert!(last.starts_with("    1. field `bio`"), "{out}");
}

#[test]
fn a_label_is_measured_by_its_trigger_and_by_its_score() {
    let measure = |subjects: &[(Option<f32>, bool, bool)]| {
        let mut measure = LabelMeasure::new("l".into(), false);
        for (index, &(score, triggered, expected)) in subjects.iter().enumerate() {
            let label = match score {
                Some(score) => scored("l", score, triggered),
                None => JudgedLabel::abstained("l".into(), AbstainReason::NoSignal),
            };
            measure.add(index + 1, &label, None, expected);
        }
        measure
    };
    let (yes, no) = ((Some(0.8), true), (Some(0.2), false));
    let on = |(score, triggered), expected| (score, triggered, expected);
    // At the policy's thresholds, and the same at 0.5 on the curve.
    for (name, subjects, counts, precision, recall) in [
        (
            "all right",
            vec![on(yes, true), on(no, false)],
            (1, 0, 0, 1),
            Some(1.0),
            Some(1.0),
        ),
        (
            "all wrong",
            vec![on(yes, false), on(no, true)],
            (0, 1, 1, 0),
            Some(0.0),
            Some(0.0),
        ),
        (
            "no positives",
            vec![on(yes, false), on(no, false)],
            (0, 1, 0, 1),
            Some(0.0),
            None,
        ),
        (
            "no predictions",
            vec![on(no, true), on(no, false)],
            (0, 0, 1, 1),
            None,
            Some(0.0),
        ),
        (
            "one abstention",
            vec![on(yes, true), (None, false, true), on(no, true)],
            (1, 0, 1, 0),
            Some(1.0),
            Some(0.5),
        ),
    ] {
        let measure = measure(&subjects);
        let curve = measure.curve();
        assert_eq!(curve.0.len(), 19);
        let at_half = curve.0.iter().find(|point| point.threshold == 0.5);
        for point in [&measure.at_the_policy().unwrap(), at_half.unwrap()] {
            let counted = (point.tp, point.fp, point.fn_, point.tn);
            assert_eq!(counted, counts, "{name}");
            assert_eq!(
                (point.precision, point.recall),
                (precision, recall),
                "{name}"
            );
        }
    }

    // A score at a threshold reaches it.
    let curve = measure(&[(Some(0.35), true, true)]).curve();
    let reached = curve.0.iter().filter(|point| point.tp == 1);
    let reached: Vec<f32> = reached.map(|point| point.threshold).collect();
    assert_eq!(reached, [0.05, 0.1, 0.15, 0.2, 0.25, 0.3, 0.35]);

    // Evidence with a low trigger holds at 0.3, evidence with a high one
    // doesn't at 0.7: no single threshold of the curve gives that.
    let shown = measure(&[(Some(0.3), true, true), (Some(0.7), false, false)]).to_string();
    for line in [
        "      at the policy's thresholds: precision 1.000, recall 1.000, TP / FP / FN 1 / 0 / 0\n",
        "      0.3        0.500      1.000   0.667  1.000  1 / 1 / 0 / 0\n",
        "      0.5        0.000      0.000   0.000  1.000  0 / 1 / 1 / 0\n",
    ] {
        assert!(shown.contains(line), "{shown}");
    }
}

#[test]
fn made_up_judgements_are_measured_set_by_set() {
    let home = Home::new();
    let lines = [
        r#"{"expected": {"conduct": []}}"#,
        r#"{"expected": {"conduct": ["nudity"], "account": "business"}}"#,
        r#"{"expected": {"account": "unclear"}}"#,
        r#"{"expected": {"account": "business"}}"#,
        r#"{"expected": {"conduct": ["nudity"]}}"#,
        r#"{"expected": {"conduct": ["nudity"]}}"#,
        r#"{}"#,
    ];
    let subjects = home.read(&lines).unwrap();
    let mut measure = Measure::new(&home.try_config().unwrap().policy, &subjects);
    let conduct = |nudity| {
        let others = [
            ("harassment", AbstainReason::NoSignal),
            ("automated", AbstainReason::NeedsModel),
        ];
        let others = others.map(|(id, reason)| JudgedLabel::abstained(id.into(), reason));
        let labels = [nudity].into_iter().chain(others).collect();
        set("conduct", SetKind::Multi, labels)
    };
    let floor_hit = JudgedLabel {
        floor_hit: true,
        ..scored("nudity", 0.6, true)
    };
    let account = |business, unclear| {
        let labels = vec![
            scored("business", business, business > 0.5),
            scored("unclear", unclear, unclear > 0.5),
        ];
        set("account", SetKind::Single, labels)
    };
    let mut abstained = account(0.9, 0.1);
    abstained.abstained = Some(AbstainReason::LowCoverage);
    let nothing = JudgedLabel::abstained("nudity".into(), AbstainReason::NoSignal);
    for (index, sets) in [
        Some(vec![
            conduct(scored("nudity", 0.6, true)),
            account(0.9, 0.1),
        ]),
        Some(vec![conduct(floor_hit), account(0.9, 0.1)]),
        Some(vec![
            conduct(scored("nudity", 0.6, true)),
            account(0.8, 0.2),
        ]),
        Some(vec![conduct(scored("nudity", 0.6, true)), abstained]),
        Some(vec![conduct(nothing), account(0.9, 0.1)]),
        None,
        Some(vec![
            conduct(scored("nudity", 0.6, true)),
            account(0.9, 0.1),
        ]),
    ]
    .into_iter()
    .enumerate()
    {
        measure.add(&TryReport {
            line: index + 1,
            outcome: sets
                .map(|sets| judgement(sets, Vec::new()))
                .ok_or("it failed".into()),
        });
    }
    let shown = measure.to_string();
    let shown: Vec<&str> = shown
        .lines()
        .filter(|line| !line.starts_with("      0.") && !line.contains("threshold  "))
        .collect();
    assert_eq!(
        shown,
        [
            "",
            "expected answers: 5 of 7 subjects measured, 1 not judged, 1 without expected answers",
            "  set `conduct`:",
            // Line 1 expects no label, so its trigger is a false positive. Line
            // 5 has no score, and still should have hit the floor.
            "    `nudity`: 2 measured, 1 left out (no signal)",
            "      at the policy's thresholds: precision 0.500, recall 1.000, TP / FP / FN 1 / 1 / 0",
            "      floor missed: line 5",
            "    `harassment`: no signal (3 left out)",
            "    `automated`: needs a model (3 left out)",
            // Line 2 is right and line 3 wrong. Line 4's set abstained.
            "  set `account`:",
            "    `business`: 2 measured, 1 left out (low coverage)",
            "      at the policy's thresholds: precision 0.500, recall 1.000, TP / FP / FN 1 / 1 / 0",
            "    `unclear`: 2 measured, 1 left out (low coverage)",
            "      at the policy's thresholds: precision -, recall 0.000, TP / FP / FN 0 / 0 / 1",
        ]
    );
}

/// A label with evidence that says `score`.
fn scored(id: &str, score: f32, triggered: bool) -> JudgedLabel {
    JudgedLabel {
        score: Some(score),
        triggered,
        abstained: None,
        audited: true,
        ..JudgedLabel::abstained(id.into(), AbstainReason::Unsure)
    }
}

fn set(id: &str, kind: SetKind, labels: Vec<JudgedLabel>) -> JudgedSet {
    JudgedSet {
        id: id.into(),
        kind,
        about: SetAbout::Content,
        labels,
        abstained: None,
    }
}

fn judgement(sets: Vec<JudgedSet>, review: Vec<ReviewEntry>) -> Judgement {
    Judgement {
        sets,
        review,
        tier: None,
        low_coverage: true,
        coverage: Coverage::default(),
        policy_revision: "r".into(),
        model_revision: None,
        judge_revision: None,
        secret_id: SubjectSecret::for_try().id().clone(),
    }
}

#[test]
fn a_report_names_every_reason_hit_and_reading() {
    let abstained = |reason| JudgedLabel::abstained(format!("{reason:?}"), reason);
    let reading = |label: &str, score, triggered| ReviewLabel {
        set: None,
        label: label.into(),
        score,
        triggered,
        partial: false,
        start: None,
        end: None,
    };
    let labels = vec![
        scored("low", 0.25, false),
        abstained(AbstainReason::NoSignal),
        abstained(AbstainReason::NeedsModel),
        abstained(AbstainReason::LowCoverage),
        abstained(AbstainReason::Unsure),
    ];
    let review = vec![
        ReviewEntry {
            unit: UnitRef::Part("p".parse().unwrap()),
            ranked: true,
            blocklist_hit: true,
            floor_hit: true,
            labels: vec![reading("a", 0.75, true), reading("b", 0.5, false)],
            injection: Some(reading("INJECTION", 0.5, true)),
        },
        ReviewEntry {
            unit: UnitRef::Field("bio".parse().unwrap()),
            ranked: false,
            blocklist_hit: false,
            floor_hit: false,
            labels: Vec::new(),
            injection: None,
        },
    ];
    let report = TryReport {
        line: 7,
        outcome: Ok(judgement(vec![set("s", SetKind::Multi, labels)], review)),
    };
    assert_eq!(
        report.to_string(),
        "line 7:\n  tier: none\n  low coverage: yes\n  set `s`:\n    `low`: 0.250\n    \
         `NoSignal`: no signal\n    `NeedsModel`: needs a model\n    \
         `LowCoverage`: low coverage\n    `Unsure`: unsure\n  review order:\n    \
         1. part `p`, blocklist hit, floor hit, `a` 0.750 triggered, `b` 0.500, \
         injection 0.500 triggered\n    2. field `bio`\n"
    );
}

/// The models of the full policy and of the small one of `docs/policy.md`.
const POLICY_PAGE_MODELS: &str = r#"
[models.nsfw]
architecture = "vit"
repo = "a/b"
id2label = { 0 = "normal", 1 = "nsfw" }
[models.category]
architecture = "siglip"
repo = "a/b"
labels = ["food_and_drink.alcohol"]
score_threshold = 0.2
[models.scene]
architecture = "siglip"
repo = "a/b"
labels = ["beach", "weapon"]
trigger = { labels = [1], threshold = 0.6 }
[models.known]
architecture = "pdq"
hash_list = "{dir}/hashes.txt"
categories = { 1 = "abuse" }
emit_hashes = true
[models.ocr]
architecture = "paddleocr_vl"
repo = "a/b"
[models.toxicity]
architecture = "bert"
repo = "a/b"
[models.injection]
architecture = "deberta_v2"
repo = "a/b"
[models.spam]
architecture = "distilbert"
repo = "a/b"
"#;

/// The subjects that `text` gives for the judge of `policy`. The media it names
/// is made, as empty files.
fn page_subjects(text: &str, policy: &str) -> anyhow::Result<Vec<SubjectLine>> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hashes.txt"), "").unwrap();
    let media = text.split("\"media\": \"").skip(1);
    for file in media.filter_map(|rest| rest.split('"').next()) {
        let file = dir.path().join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "").unwrap();
    }
    let subjects = dir.path().join("subjects.jsonl");
    std::fs::write(&subjects, text).unwrap();
    let config = POLICY_PAGE_MODELS.replace("{dir}", &dir.path().display().to_string());
    let config: Config = config.parse().unwrap();
    let judge = JudgeConfig::new("p.toml", policy);
    let config = TryConfig::new(&config, "profiles", judge, dir.path()).unwrap();
    SubjectLine::read_file(&subjects, &config)
}

#[test]
fn the_subjects_files_of_the_docs_are_read_with_their_expected_answers() {
    let page = DocsPage::read("policy.md");
    let policies = page.blocks("toml");
    let small = policies
        .iter()
        .find(|block| block.text.starts_with("# A small policy"))
        .expect("the page has a small policy");
    let files = page.blocks("jsonl");
    let [of_small, of_full] = files.as_slice() else {
        panic!("the page has {} subjects files, not 2", files.len());
    };
    for (file, policy, set) in [
        (of_small, small.text.as_str(), "media"),
        (of_full, FULL_POLICY, "account_type"),
    ] {
        let subjects = page_subjects(&file.text, policy)
            .unwrap_or_else(|e| panic!("docs/policy.md:{}: {e:#}", file.line));
        assert_eq!(subjects.len(), file.text.lines().count());
        assert!(subjects.iter().all(|s| s.expected.contains_key(set)));
    }

    let wrong = of_small.text.replace("[\"nudity\"]", "[\"nude\"]");
    let error = page_subjects(&wrong, &small.text).err().unwrap();
    assert!(
        format!("{error:#}").ends_with("line 1: `expected`: set `media` has no label `nude`"),
        "{error:#}"
    );
}
