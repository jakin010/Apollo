//! `docs/policy.md` against the policy file as this crate reads it: its
//! samples, and a row for every key.

use std::collections::{BTreeMap, BTreeSet};

use apollo_domain::testing::{DocsBlock, DocsPage};
use apollo_policy::PolicyFile;

const FULL: &str = include_str!("../src/testing/full_policy.toml");

/// How the small policy starts.
const SMALL: &str = "# A small policy";

/// What is wrong with the `toml` blocks of the page.
fn problems(blocks: &[DocsBlock]) -> Vec<String> {
    let mut problems = Vec::new();
    if !blocks.iter().any(|block| block.text == FULL) {
        problems.push("no block is the full policy, byte for byte".to_string());
    }
    let small = blocks.iter().find(|block| block.text.starts_with(SMALL));
    match small.map(|small| small.text.parse::<PolicyFile>()) {
        None => problems.push("no block is the small policy".to_string()),
        Some(Err(e)) => problems.push(format!("the small policy: {e}")),
        Some(Ok(_)) => {}
    }
    let small = small.map_or("", |small| &small.text);
    for DocsBlock { line, text } in blocks {
        if !FULL.contains(text) && !small.contains(text.as_str()) {
            problems.push(format!("line {line}: in neither policy"));
        }
    }
    problems
}

/// The keys of each table of a policy file, by the table's own key.
struct Keys(BTreeMap<&'static str, BTreeSet<String>>);

impl Keys {
    /// Asks the parser: it names the keys of a table that has an unknown one.
    fn of_the_parser() -> Self {
        let tables = [
            ("", "x = 1"),
            ("coverage", "coverage = { x = 1 }"),
            ("screens", "screens = { x = 1 }"),
            ("screens.text", "screens.text = { x = 1 }"),
            ("screens.text.stages", "screens.text.stages = [{ x = 1 }]"),
            (
                "screens.text.stages.steps",
                "screens.text.stages = [{ steps = [{ x = 1 }] }]",
            ),
            (
                "screens.text.stages.steps.stop_if",
                "screens.text.stages = [{ steps = [{ stop_if = { x = 1 } }] }]",
            ),
            ("screens.image", "screens.image = { x = 1 }"),
            (
                "screens.image.require",
                "screens.image.require = [{ x = 1 }]",
            ),
            ("screens.video", "screens.video = { x = 1 }"),
            (
                "screens.video.require",
                "screens.video.require = [{ x = 1 }]",
            ),
            ("injection", "injection = { x = 1 }"),
            ("tiers", "tiers = [{ x = 1 }]"),
            ("audit", "audit = { x = 1 }"),
            ("audit.rates", "audit.rates = { x = 1 }"),
            ("sets", "sets = [{ x = 1 }]"),
            ("sets.abstain", "sets = [{ abstain = { x = 1 } }]"),
            ("sets.labels", "sets = [{ labels = [{ x = 1 }] }]"),
            (
                "sets.labels.evidence",
                "sets = [{ labels = [{ evidence = [{ x = 1 }] }] }]",
            ),
            (
                "sets.labels.floor",
                "sets = [{ labels = [{ floor = { x = 1 } }] }]",
            ),
        ];
        let keys = tables.map(|(table, text)| {
            let error = toml::from_str::<PolicyFile>(text).expect_err("`x` is no key");
            let message = error.message();
            let expected = message
                .strip_prefix("unknown field `x`, expected ")
                .unwrap_or_else(|| panic!("{table}: {message}"));
            let keys = expected.split('`').skip(1).step_by(2).map(String::from);
            (table, keys.collect())
        });
        Self(keys.into())
    }

    /// Their full names, those of the tables among them.
    fn full_names(&self) -> BTreeSet<String> {
        let names = self.0.iter().flat_map(|(table, keys)| {
            keys.iter().map(move |key| match *table {
                "" => key.clone(),
                table => format!("{table}.{key}"),
            })
        });
        names.collect()
    }
}

#[test]
fn the_policies_of_the_page_are_the_full_one_and_the_small_one() {
    let problems = problems(&DocsPage::read("policy.md").blocks("toml"));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn a_page_with_another_policy_is_refused() {
    let block = |line, text: &str| DocsBlock {
        line,
        text: text.into(),
    };
    let small = format!("{SMALL}.\nsets = []\n");
    let good = [
        block(3, &small),
        block(9, FULL),
        block(200, "[coverage]\nmax_cut = 0"),
    ];
    assert_eq!(problems(&good), Vec::<String>::new());

    let changed = FULL.replace("severity = 100", "severity = 99");
    assert_eq!(
        problems(&[block(3, &small), block(9, &changed)]),
        [
            "no block is the full policy, byte for byte",
            "line 9: in neither policy"
        ]
    );
    let part = block(200, "[coverage]\nmax_cut = 1");
    assert_eq!(
        problems(&[block(3, &small), block(9, FULL), part]),
        ["line 200: in neither policy"]
    );
    let wrong = format!("{SMALL}.\nsets = []\nrole = []\n");
    assert_eq!(
        problems(&[block(3, &wrong), block(9, FULL)]),
        ["the small policy: role: key `role` is unknown"]
    );
}

/// The keys the page names, in a row of a table or, for a table of the policy,
/// in a heading.
fn documented(page: &DocsPage) -> BTreeSet<String> {
    let root = Keys::of_the_parser().0[""].clone();
    let rows = page.rows().into_iter().map(|(name, _)| name);
    let headings = page.text.lines().filter(|line| line.starts_with("### `["));
    let tables = headings
        .flat_map(|line| line.split('`').skip(1).step_by(2))
        .map(|table| table.trim_matches(['[', ']']).to_string());
    rows.chain(tables)
        .filter(|name| root.contains(name.split('.').next().unwrap_or_default()))
        .collect()
}

#[test]
fn the_page_names_every_key_and_no_other() {
    let keys = Keys::of_the_parser().full_names();
    let page = DocsPage::read("policy.md");
    let shown = documented(&page);
    let missing: Vec<&String> = keys.difference(&shown).collect();
    assert!(missing.is_empty(), "not on the page: {missing:?}");
    let unknown: Vec<&String> = shown.difference(&keys).collect();
    assert!(unknown.is_empty(), "no such key: {unknown:?}");

    let without = DocsPage {
        text: page.text.replace("| `sets.labels.floor.min_count` |", ""),
        ..page
    };
    let shown = documented(&without);
    let missing: Vec<&String> = keys.difference(&shown).collect();
    assert_eq!(missing, ["sets.labels.floor.min_count"]);
}
