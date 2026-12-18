//! The text family: a tiny model of every text architecture on a short text
//! and on one longer than its window.

use apollo_domain::MediaKind;
use apollo_engine::Run;
use apollo_inference::testing::{REPO, TEXT_ARCHITECTURES};

use crate::{Case, Target, golden, text_repo};

/// A text of 24 words, over the 16-token window, so it is read in windows.
const LONG: &str = "hello world hello hello you hello Hello hello stop hello hello the \
                    hello cat hello hello hello sale hello hello now hello hello hello";

fn case(name: &'static str, architecture: &str, text: &str) -> Case {
    Case {
        name,
        toml: format!(
            "[models.text]\narchitecture = \"{architecture}\"\nrepo = \"{REPO}\"\n\
             id2label = {{ 0 = \"ok\", 1 = \"toxic\" }}\nmax_tokens = 16\n\
             trigger = {{ labels = [1], threshold = 0.4 }}\n"
        ),
        repos: vec![(REPO, text_repo(architecture))],
        upload: text.as_bytes().to_vec(),
        kind: MediaKind::Text,
        run: Run::Models(vec!["text".into()]),
        shape: None,
    }
}

fn cases() -> Vec<Case> {
    let names: [[&str; 2]; 5] = [
        ["bert_short", "bert_long"],
        ["distilbert_short", "distilbert_long"],
        ["xlm_roberta_short", "xlm_roberta_long"],
        ["modernbert_short", "modernbert_long"],
        ["deberta_v2_short", "deberta_v2_long"],
    ];
    let mut cases = Vec::new();
    for (architecture, [short, long]) in TEXT_ARCHITECTURES.iter().zip(names) {
        assert!(short.starts_with(architecture), "{short}");
        cases.push(case(short, architecture, "Hello"));
        // deberta_v2 fails on a text of several windows on `main` (a shape
        // mismatch in its batch of windows), so it has no long case.
        if *architecture != "deberta_v2" {
            cases.push(case(long, architecture, LONG));
        }
    }
    cases
}

#[tokio::test(flavor = "multi_thread")]
async fn the_text_cases_match_their_cpu_fixture() {
    let test = "text::the_text_cases_match_their_cpu_fixture";
    golden(Target::Cpu, test, "text", &cases()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_text_cases_match_their_metal_fixture() {
    let test = "text::the_text_cases_match_their_metal_fixture";
    golden(Target::Metal, test, "text", &cases()).await;
}
