//! The engine handle's catalog: each configured model with its labels,
//! from the config, a labels file, the Hub cache, or pending, and each judge
//! with what a request to it can hold.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use apollo_config::Config;
use apollo_domain::MediaKind;
use apollo_domain::judgement::{SetAbout, SetKind};
use apollo_domain::model::{Architecture, ModelLabels};
use apollo_domain::subject::AttributeType;
use apollo_inference::testing::{REPO, cache_with};
use apollo_inference::{Hub, LabelDownloadError};

use crate::dto::catalog_entry::CatalogEntry;
use crate::dto::catalog_judge::{CatalogJudge, CatalogSet};
use crate::judge::JudgeState;
use crate::lifecycle::Engine;
use crate::testing::config::{CLASSIFY, JUDGED, config_in, policy_with};
use crate::testing::fixture::Fixture;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::{judging, secret, wait_within};

/// The config.json of [`REPO`], with labels 0 = normal and 1 = nsfw.
const REPO_CONFIG: &[u8] = br#"{"id2label": {"0": "normal", "1": "nsfw"}, "hidden_size": 8}"#;

/// The tiny models' folders, holding the database too.
fn tiny() -> TinyFolders {
    TinyLive::new("").into_shared().1
}

/// `toml` over the tiny models, its Hub cache at `cache` when given.
fn tiny_config(folders: &TinyFolders, cache: Option<&Path>, toml: &str) -> Config {
    let mut config = config_in(folders.dir(), folders.models(), toml);
    if let Some(cache) = cache {
        config.app.cache_dir = Some(cache.to_string_lossy().into_owned());
    }
    config
}

async fn engine(folders: &TinyFolders, cache: Option<&Path>, toml: &str) -> Engine {
    Fixture::engine(tiny_config(folders, cache, toml), None)
        .await
        .unwrap()
}

/// A model's name and its labels as `(id, name)`; `None` while pending.
type Listed<'a> = (&'a str, Option<Vec<(u32, &'a str)>>);

/// Each model's name and its labels.
fn listed(catalog: &[CatalogEntry]) -> Vec<Listed<'_>> {
    catalog
        .iter()
        .map(|entry| {
            let labels = match &entry.labels {
                ModelLabels::Known(labels) => {
                    Some(labels.iter().map(|l| (l.id, l.name.as_str())).collect())
                }
                ModelLabels::LabelsPending => None,
            };
            (entry.name.as_str(), labels)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_catalog_lists_models_their_labels_and_what_they_read() {
    let folders = tiny();
    let toml = r#"
        [models.category]
        architecture = "vit"
        path = "{models}/vit"
        id2label = { 0 = "food", 1 = "sports" }
        [models.general]
        architecture = "vit"
        path = "{models}/vit"
        id2label = { 0 = "a", 1 = "b" }
        enabled = false
        [models.nsfw]
        architecture = "vit"
        repo = "test/nsfw"
        [models.toxicity]
        architecture = "bert"
        path = "{models}/bert"
        id2label = { 0 = "ok", 1 = "toxic" }

        [[plans.moderation.stages]]
        steps = [{ model = "nsfw", stop_if = { labels = [1], threshold = 0.85 } }]
        [[plans.moderation.stages]]
        steps = [{ model = "category" }]
    "#;
    let engine = engine(&folders, None, toml).await;
    let catalog = engine.catalog();

    assert_eq!(
        listed(&catalog),
        [
            ("category", Some(vec![(0, "food"), (1, "sports")])),
            ("general", Some(vec![(0, "a"), (1, "b")])),
            // A vit whose config.json isn't cached: its labels aren't known
            // yet, and the catalog fetches nothing.
            ("nsfw", None),
            ("toxicity", Some(vec![(0, "ok"), (1, "toxic")])),
        ]
    );
    let modality: Vec<_> = catalog.iter().map(|entry| entry.modality).collect();
    assert_eq!(
        modality,
        [
            MediaKind::Image,
            MediaKind::Image,
            MediaKind::Image,
            MediaKind::Text
        ]
    );
    assert_eq!(catalog[3].architecture, Architecture::Bert);
    assert_eq!(catalog[1].device, None, "a disabled model has no worker");
    assert!(catalog[0].device.is_some());
    let nsfw = &catalog[2];
    assert_eq!(
        (nsfw.repo.as_str(), nsfw.revision.as_str()),
        ("test/nsfw", "main")
    );
    // A plan waiting on pending labels is not disabled.
    assert!(engine.status().disabled_plans.is_empty());
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn configured_labels_are_listed_with_an_empty_cache_and_no_hub() {
    let folders = tiny();
    let dir = folders.dir();
    let bare = dir.join("bare.json");
    std::fs::write(&bare, r#"{"1": "nsfw", "0": "normal"}"#).unwrap();
    let config_json = dir.join("config.json");
    std::fs::write(
        &config_json,
        r#"{"id2label": {"0": "neutral", "1": "toxic"}, "hidden_size": 768}"#,
    )
    .unwrap();
    let toml = format!(
        "[models.inline]\narchitecture = \"vit\"\nrepo = \"test/inline\"\n\
         id2label = {{ 0 = \"safe\", 1 = \"unsafe\" }}\n\
         labels_file = \"{}\"\n\
         [models.bare]\narchitecture = \"vit\"\nrepo = \"test/bare\"\nlabels_file = {:?}\n\
         [models.config]\narchitecture = \"bert\"\nrepo = \"test/config\"\nlabels_file = {:?}\n",
        dir.join("missing.json").display(),
        bare.display().to_string(),
        config_json.display().to_string(),
    );
    let empty = tempfile::tempdir().unwrap();
    let engine = engine(&folders, Some(empty.path()), &toml).await;
    assert_eq!(
        listed(&engine.catalog()),
        [
            ("bare", Some(vec![(0, "normal"), (1, "nsfw")])),
            ("config", Some(vec![(0, "neutral"), (1, "toxic")])),
            ("inline", Some(vec![(0, "safe"), (1, "unsafe")])),
        ]
    );
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_classification_model_lists_labels_once_known_and_a_text_reader_none() {
    let folders = tiny();
    let cache = cache_with(&[("config.json", REPO_CONFIG)]);
    let list = folders.dir().join("list.txt");
    std::fs::write(&list, format!("{} 1\n", "ab".repeat(32))).unwrap();
    let toml = format!(
        "[models.vit]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n\
         [models.vit_off]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\nenabled = false\n\
         [models.bert]\narchitecture = \"bert\"\nrepo = \"test/bert\"\n\
         id2label = {{ 0 = \"neutral\", 1 = \"toxic\" }}\n\
         [models.bert_off]\narchitecture = \"bert\"\nrepo = \"test/bert\"\nenabled = false\n\
         id2label = {{ 0 = \"neutral\", 1 = \"toxic\" }}\n\
         [models.siglip]\narchitecture = \"siglip\"\nrepo = \"test/siglip\"\n\
         labels = [\"food\", \"sports\"]\n\
         [models.pdq]\narchitecture = \"pdq\"\nhash_list = \"{}\"\n\
         categories = {{ 1 = \"known\" }}\n\
         [models.ocr]\narchitecture = \"paddleocr_vl\"\nrepo = \"test/ocr\"\n",
        list.display()
    );
    let engine = engine(&folders, Some(cache.path()), &toml).await;

    // A model that reads text off an image has no labels, and is never
    // pending.
    assert_eq!(
        listed(&engine.catalog()),
        [
            ("bert", Some(vec![(0, "neutral"), (1, "toxic")])),
            ("bert_off", Some(vec![(0, "neutral"), (1, "toxic")])),
            ("ocr", Some(vec![])),
            ("pdq", Some(vec![(1, "known")])),
            ("siglip", Some(vec![(0, "food"), (1, "sports")])),
            ("vit", Some(vec![(0, "normal"), (1, "nsfw")])),
            ("vit_off", Some(vec![(0, "normal"), (1, "nsfw")])),
        ]
    );
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_catalog_reads_the_labels_of_the_config_in_effect() {
    let folders = tiny();
    let cache = cache_with(&[("config.json", REPO_CONFIG)]);
    let inline = |names: &str| {
        format!(
            "[models.vit]\narchitecture = \"vit\"\nrepo = \"{REPO}\"\n\
             [models.bert]\narchitecture = \"bert\"\nrepo = \"test/bert\"\nid2label = {names}\n"
        )
    };
    let first = inline("{ 0 = \"a\", 1 = \"b\" }");
    let engine = engine(&folders, Some(cache.path()), &first).await;
    assert_eq!(
        listed(&engine.catalog()),
        [
            ("bert", Some(vec![(0, "a"), (1, "b")])),
            ("vit", Some(vec![(0, "normal"), (1, "nsfw")])),
        ]
    );

    // The new id2label is listed. The repo's labels stay known with the
    // same repo and revision, also once its config.json is gone.
    std::fs::remove_dir_all(cache.path()).unwrap();
    let changed = inline("{ 0 = \"x\", 1 = \"y\", 2 = \"z\" }");
    engine
        .reload(tiny_config(&folders, Some(cache.path()), &changed))
        .await
        .unwrap();
    assert_eq!(
        listed(&engine.catalog()),
        [
            ("bert", Some(vec![(0, "x"), (1, "y"), (2, "z")])),
            ("vit", Some(vec![(0, "normal"), (1, "nsfw")])),
        ]
    );

    // Another revision has labels of its own, not known yet; so has a model
    // whose labels come from the repo now.
    let moved = changed
        .replace(
            "repo = \"test/bert\"\nid2label = { 0 = \"x\", 1 = \"y\", 2 = \"z\" }\n",
            "repo = \"test/bert\"\n",
        )
        .replace(
            &format!("repo = \"{REPO}\"\n"),
            &format!("repo = \"{REPO}\"\nrevision = \"v2\"\n"),
        );
    engine
        .reload(tiny_config(&folders, Some(cache.path()), &moved))
        .await
        .unwrap();
    assert_eq!(listed(&engine.catalog()), [("bert", None), ("vit", None)]);
    engine.shutdown().await;
}

#[tokio::test]
async fn test_engines_download_labels_from_a_hub_that_never_reaches_the_network() {
    let endpoint = Engine::OFFLINE_HUB.to_string();
    assert!(endpoint.starts_with("http://127.0.0.1:"), "{endpoint}");

    let cache = tempfile::tempdir().unwrap();
    let started = std::time::Instant::now();
    let fetched = tokio::task::spawn_blocking(move || {
        Hub::download_labels(REPO, "main", Some(cache.path()), Some(&endpoint))
    })
    .await
    .unwrap();
    assert!(
        matches!(fetched, Err(LabelDownloadError::Fetch(_))),
        "{fetched:?}"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

/// A policy over the models of [`JUDGED`] that uses every key the catalog
/// shows. No list in it is in alphabetical order.
const EVERY_KEY: &str = r#"
    fields = ["username", "bio"]
    roles = ["post", "avatar", "comment"]

    [attributes]
    verified = "boolean"
    followers = "integer"
    signup_country = "text"
    reply_rate = "number"

    [[screens.text.stages]]
    steps = [{ model = "bert" }]
    [screens.image]
    require = [{ model = "vit" }]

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
    review_from = 0.5
    evidence = [{ model = "vit", label = "nsfw", trigger = 0.85 }]
    [[sets.labels]]
    id = "harassment"
    severity = 60
    review_from = 0.6
    evidence = [{ model = "bert", label = "toxic", trigger = 0.8 }]

    [[sets]]
    id = "account_type"
    kind = "single"
    about = "subject"
    abstain = { id = "unclear", definition = "There is not enough to tell." }
    [[sets.labels]]
    id = "person"
    definition = "One person, posting for themselves."
    [[sets.labels]]
    id = "business"
    definition = "A shop or other company."
"#;

/// Added to [`JUDGED`]: a judge that waits for labels, one on a database list,
/// and their models.
const NOT_READY: &str = r#"
    [blocklist]
    poll_secs = 3600

    [models.late]
    architecture = "vit"
    repo = "test/late"
    [models.hash]
    architecture = "pdq"
    hash_source = "database"
    list = "known"
    emit_hashes = true
    categories = { 1 = "known" }
    max_distance = 31

    [judges.waiting]
    policy = "waiting.toml"
    [judges.listed]
    policy = "listed.toml"
"#;

fn set_policy(config: &mut Config, judge: &str, policy: &str) {
    config
        .judges
        .get_mut(judge)
        .unwrap()
        .set_policy_text(policy);
}

/// The engine over `config` with a subject secret, once the judge `profiles`
/// is ready.
async fn judging_engine(config: Config) -> Engine {
    let store = apollo_storage::store::open(&config.database).await.unwrap();
    let engine = judging(config, store, secret("1"));
    let ready = || {
        let judges = engine.catalog_judges();
        let profiles = judges.iter().find(|j| j.name.as_str() == "profiles");
        profiles.unwrap().state == JudgeState::Ready
    };
    assert!(wait_within(Duration::from_secs(60), ready).await);
    engine
}

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(ToString::to_string).collect()
}

/// The judge `name` in `state`, under `testing::config::PROFILES_POLICY`.
fn of_profiles_policy(name: &str, state: JudgeState) -> CatalogJudge {
    CatalogJudge {
        name: name.parse().unwrap(),
        state,
        fields: vec!["bio".parse().unwrap()],
        roles: strings(&["post"]),
        attributes: BTreeMap::new(),
        sets: vec![CatalogSet {
            id: "conduct".into(),
            kind: SetKind::Multi,
            about: SetAbout::Content,
            label_ids: strings(&["nudity", "harassment"]),
            abstain_id: None,
        }],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_catalog_lists_everything_a_judge_takes_and_answers_with() {
    let folders = tiny();
    let mut config = tiny_config(&folders, None, JUDGED);
    set_policy(&mut config, "profiles", EVERY_KEY);
    let engine = judging_engine(config).await;

    let expected = CatalogJudge {
        name: "profiles".parse().unwrap(),
        state: JudgeState::Ready,
        fields: vec!["username".parse().unwrap(), "bio".parse().unwrap()],
        roles: strings(&["post", "avatar", "comment"]),
        attributes: BTreeMap::from([
            ("followers".into(), AttributeType::Integer),
            ("reply_rate".into(), AttributeType::Number),
            ("signup_country".into(), AttributeType::Text),
            ("verified".into(), AttributeType::Boolean),
        ]),
        sets: vec![
            CatalogSet {
                id: "conduct".into(),
                kind: SetKind::Multi,
                about: SetAbout::Content,
                label_ids: strings(&["nudity", "harassment"]),
                abstain_id: None,
            },
            CatalogSet {
                id: "account_type".into(),
                kind: SetKind::Single,
                about: SetAbout::Subject,
                label_ids: strings(&["person", "business"]),
                abstain_id: Some("unclear".into()),
            },
        ],
    };
    assert_eq!(engine.catalog_judges(), [expected]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_that_waits_for_labels_or_a_blocklist_is_listed_in_full() {
    let folders = tiny();
    let mut config = tiny_config(&folders, None, &format!("{JUDGED}{NOT_READY}"));
    let waiting = policy_with(
        "model = \"vit\", label = \"nsfw\"",
        "model = \"late\", label = \"nsfw\"",
    );
    set_policy(&mut config, "waiting", &waiting);
    let listed = policy_with(
        "require = [{ model = \"vit\" }]",
        "require = [{ model = \"vit\" }, { model = \"hash\" }]",
    );
    set_policy(&mut config, "listed", &listed);
    let engine = judging_engine(config).await;

    let unavailable = |reason: &str| JudgeState::Unavailable(reason.into());
    assert_eq!(
        engine.catalog_judges(),
        [
            of_profiles_policy("listed", unavailable("blocklist `known` isn't loaded")),
            of_profiles_policy("profiles", JudgeState::Ready),
            of_profiles_policy(
                "waiting",
                unavailable("the policy waits for the labels of `late`")
            ),
        ]
    );
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_lists_a_judge_s_new_sets_and_no_added_judge() {
    let folders = tiny();
    let engine = judging_engine(tiny_config(&folders, None, JUDGED)).await;
    let before = of_profiles_policy("profiles", JudgeState::Ready);
    assert_eq!(engine.catalog_judges(), [before]);

    let with_added = format!("{JUDGED}[judges.added]\npolicy = \"added.toml\"\n");
    let mut config = tiny_config(&folders, None, &with_added);
    set_policy(&mut config, "profiles", EVERY_KEY);
    let report = engine.reload(config).await.unwrap();
    assert_eq!(report.restart_required, ["judges.added"]);

    let judges = engine.catalog_judges();
    let names: Vec<_> = judges.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(names, ["profiles"]);
    let sets: Vec<_> = judges[0].sets.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(sets, ["conduct", "account_type"]);
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_config_without_judges_lists_none() {
    let folders = tiny();
    let engine = engine(&folders, None, CLASSIFY).await;
    assert_eq!(engine.catalog_judges(), []);
    assert_eq!(
        listed(&engine.catalog()),
        [("vit", Some(vec![(0, "normal"), (1, "nsfw")]))]
    );
    engine.shutdown().await;
}
