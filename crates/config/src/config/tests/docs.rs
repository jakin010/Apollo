//! The `toml` blocks of `docs/*.md`, but for `policy.md`, and the keys of the
//! settings of judges on the configuration page.

use std::path::Path;

use apollo_domain::testing::{DocsBlock, DocsPage};
use toml::{Table, Value};

use crate::{AppConfig, Config, JudgeConfig, LimitsConfig, Taxonomy};

/// The blocks that aren't Apollo config, by page and first line: taxonomies.
const TAXONOMIES: [(&str, &str); 1] = [("configuration.md", "[scene]")];

/// The models and strategies the blocks name without defining them.
const COMPLETION: &str = r#"
[models.general]
architecture = "vit"
repo = "a/b"
[models.nsfw]
architecture = "vit"
repo = "a/b"
id2label = { 0 = "normal", 1 = "nsfw" }
[models.category]
architecture = "siglip"
repo = "a/b"
labels = ["cat", "dog"]
[models.ocr]
architecture = "paddleocr_vl"
repo = "a/b"
[models.toxicity]
architecture = "bert"
repo = "a/b"
[models.injection]
architecture = "deberta_v2"
repo = "a/b"

[strategies.representative]
sampling = [{ step = 1, method = "uniform", count = 16 }]
[strategies.progressive_scan]
sampling = [{ step = 1, method = "iframes" }]
[strategies.every_second]
sampling = [{ step = 1, method = "fps", fps = 1 }]
"#;

const POLICY: &str = "[[sets]]\nid = \"s\"\nkind = \"multi\"\nabout = \"content\"\n\
                      [[sets.labels]]\nid = \"l\"\n";

/// A folder with the files the blocks name.
fn folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for folder in ["policies", "models/nsfw", "tls"] {
        std::fs::create_dir_all(dir.path().join(folder)).unwrap();
    }
    for (file, text) in [
        (
            "taxonomy.example.toml",
            include_str!("../../../../../taxonomy.example.toml"),
        ),
        ("blocklist.txt", ""),
        ("policies/profiles.toml", POLICY),
        (
            "models/nsfw/config.json",
            r#"{"id2label": {"0": "normal", "1": "nsfw"}}"#,
        ),
        ("models/nsfw/model.safetensors", ""),
        ("models/nsfw/preprocessor_config.json", "{}"),
        ("tls/fullchain.pem", ""),
        ("tls/privkey.pem", ""),
    ] {
        std::fs::write(dir.path().join(file), text).unwrap();
    }
    dir
}

/// Puts the keys of `block` over those of `table`. A model that names its
/// architecture is a whole one, so it takes the place of the other.
fn lay_over(table: &mut Table, block: Table) {
    for (key, value) in block {
        match (table.get_mut(&key), value) {
            (Some(Value::Table(under)), Value::Table(over))
                if !over.contains_key("architecture") =>
            {
                lay_over(under, over);
            }
            (_, value) => {
                table.insert(key, value);
            }
        }
    }
}

/// What is wrong with the sample `text`, whose files are in `folder`. It is
/// checked as a whole config, completed with what it leaves out.
fn problem(text: &str, folder: &Path) -> Option<String> {
    let tls = folder.join("tls").display().to_string();
    let block: Table = match text.replace("/etc/apollo/tls", &tls).parse() {
        Ok(block) => block,
        Err(e) => return Some(e.to_string()),
    };
    let mut config: Table = COMPLETION.parse().unwrap();
    lay_over(&mut config, block);
    let path = folder.join("config.toml");
    std::fs::write(&path, config.to_string()).unwrap();
    Config::load_from(&path)
        .and_then(|config| config.validate())
        .err()
        .map(|e| e.to_string())
}

#[test]
fn every_toml_block_of_the_docs_is_a_config_that_validates() {
    let folder = folder();
    let mut taxonomies = Vec::new();
    let mut problems = Vec::new();
    let mut configs = 0;
    for page in DocsPage::all() {
        if page.name == "policy.md" {
            continue;
        }
        for DocsBlock { line, text } in page.blocks("toml") {
            let first = text.lines().next().unwrap_or_default();
            let named = TAXONOMIES
                .into_iter()
                .find(|named| *named == (page.name.as_str(), first));
            let found = if let Some(named) = named {
                taxonomies.push(named);
                Taxonomy::parse(&text).err().map(|e| e.to_string())
            } else {
                configs += 1;
                problem(&text, folder.path())
            };
            problems.extend(found.map(|e| format!("docs/{}:{line}: {e}", page.name)));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert_eq!(taxonomies, TAXONOMIES);
    assert!(configs > 0, "no block was found");
}

#[test]
fn a_wrong_toml_block_is_refused() {
    let folder = folder();
    for (block, expected) in [
        ("[app]\nport = 80", None),
        ("[app\nport = 80", Some("TOML parse error")),
        ("[app]\nprot = 80", Some("prot")),
        (
            "[judges.profiles]\npolicy = \"none.toml\"",
            Some("none.toml"),
        ),
        ("[models.nsfw]\nvideo_strategy = \"none\"", Some("none")),
        (
            "[models.nsfw.trigger]\nlabels = [7]\nthreshold = 0.5",
            Some("7"),
        ),
    ] {
        let problem = problem(block, folder.path());
        match expected {
            None => assert_eq!(problem, None, "{block}"),
            Some(part) => {
                let problem = problem.unwrap_or_else(|| panic!("accepted: {block}"));
                assert!(problem.contains(part), "{block}: {problem}");
            }
        }
    }
}

/// What the table of `section` in the page `text` lacks of `keys`, each with
/// the start of its default cell.
fn missing_keys(text: &str, section: &str, keys: &[(&str, String)]) -> Vec<String> {
    let heading = format!("## `[{section}]`");
    let lines = text.lines().skip_while(|line| !line.starts_with(&heading));
    let of_section: Vec<&str> = lines
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .collect();
    let page = DocsPage {
        name: section.into(),
        text: of_section.join("\n"),
    };
    let rows = page.rows();
    keys.iter()
        .filter(|(key, default)| {
            !rows.iter().any(|(name, cells)| {
                name == key && cells.get(1).is_some_and(|cell| cell.starts_with(default))
            })
        })
        .map(|(key, default)| format!("[{section}].{key} with the default {default}"))
        .collect()
}

#[test]
fn the_configuration_page_has_every_setting_of_judges_with_its_default() {
    let judge = JudgeConfig::new("p.toml", "");
    let table = Table::try_from(&judge).unwrap();
    let judge: Vec<(&str, String)> = table
        .iter()
        .map(|(key, value)| match key.as_str() {
            "policy" => ("policy", "*(required)*".into()),
            key => (key, format!("`{value}`")),
        })
        .collect();
    let app = AppConfig::default();
    let limits = LimitsConfig::default();
    let app = [
        (
            "max_concurrent_bulk",
            "*(half of `max_concurrent`".to_string(),
        ),
        ("max_pending_bulk", format!("`{}`", app.max_pending_bulk)),
        ("max_wait", format!("`\"{}\"`", app.max_wait)),
    ];
    let limits = [
        (
            "max_subject_parts",
            format!("`{}`", limits.max_subject_parts),
        ),
        (
            "max_subject_bytes",
            format!("`\"{}\"`", limits.max_subject_bytes),
        ),
    ];
    let privacy = [("subject_key_secret_file", "*(none)*".to_string())];

    let page = DocsPage::read("configuration.md").text;
    let mut missing = missing_keys(&page, "judges.<name>", &judge);
    missing.extend(missing_keys(&page, "app", &app));
    missing.extend(missing_keys(&page, "limits", &limits));
    missing.extend(missing_keys(&page, "privacy", &privacy));
    assert!(missing.is_empty(), "not on the page: {missing:#?}");

    let without = page.replace("| `max_queued` |", "| `max_waiting` |");
    assert_eq!(
        missing_keys(&without, "judges.<name>", &judge),
        ["[judges.<name>].max_queued with the default `64`"]
    );
}
