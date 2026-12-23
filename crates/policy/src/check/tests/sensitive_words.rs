use super::fixture::{replace, uncut_facts, warnings};
use crate::PolicyFile;
use crate::check::SensitiveWords;
use crate::testing::FULL_POLICY;

fn groups(text: &str) -> Vec<&'static str> {
    let named = SensitiveWords::named_in(text);
    named.into_iter().map(|(group, _)| group).collect()
}

#[test]
fn each_group_is_found_as_whole_words() {
    for (group, texts) in [
        (
            "age",
            ["minor", "Kids", "under-age", "CHILDREN's", "youths"],
        ),
        (
            "ethnicity",
            ["race", "nationalities", "asian_user", "Romas", "ethnicity2"],
        ),
        (
            "religion",
            ["jewish", "Muslims", "a.sikh.b", "religion", "atheists"],
        ),
        (
            "orientation",
            ["gay", "gays", "LGBTQ", "is-queer", "orientations"],
        ),
        (
            "health",
            [
                "health_clinic", "illnesses", "diagnoses", "disabilities", "aids",
            ],
        ),
    ] {
        for text in texts {
            assert_eq!(groups(text), [group], "{text}");
        }
    }
    for text in [
        "", "average", "packages", "black", "white", "straight", "patient", "aid", "healthy",
        "childish", "trace", "42",
    ] {
        assert_eq!(groups(text), [""; 0], "{text}");
    }
}

#[test]
fn every_group_of_a_text_is_named_once_with_its_first_word() {
    assert_eq!(
        SensitiveWords::named_in("Cancer in Teens, a minor, or AIDS."),
        [
            ("age", "teens".to_string()),
            ("health", "cancer".to_string())
        ]
    );
}

/// The errors of a policy, or its warnings when it has none.
fn problems(from: &str, to: &str) -> Vec<String> {
    let text = replace(FULL_POLICY, from, to);
    let file: PolicyFile = text.parse().unwrap();
    match file.compile(&uncut_facts(), None) {
        Ok(_) => warnings(&text, &uncut_facts()),
        Err(errors) => {
            let errors = errors.iter().map(|error| format!("error: {error}"));
            errors.collect()
        }
    }
}

#[test]
fn a_sensitive_label_id_is_an_error_only_about_the_subject() {
    let end = "a set about the subject can't judge that";
    for (from, to, problem) in [
        (
            r#"id = "automated""#,
            r#"id = "minor""#,
            format!("error: sets[1].labels[1].id: label id `minor` names age; {end}"),
        ),
        (
            r#"id = "person""#,
            r#"id = "Health_clinic""#,
            format!("error: sets[2].labels[1].id: label id `Health_clinic` names health; {end}"),
        ),
        (
            r#"id = "unclear""#,
            r#"id = "race-unknown""#,
            format!("error: sets[2].abstain.id: label id `race-unknown` names ethnicity; {end}"),
        ),
        (
            r#"id = "nudity""#,
            r#"id = "child_nudity""#,
            "sets[0].labels[1].id: label id `child_nudity` names age".to_string(),
        ),
    ] {
        assert_eq!(problems(from, to), [problem]);
    }
}

#[test]
fn a_sensitive_abstain_id_about_the_content_is_a_warning() {
    let from = "kind = \"single\"\nabout = \"subject\"\nabstain = { id = \"unclear\"";
    let to = "kind = \"single\"\nabout = \"content\"\nabstain = { id = \"no_religion\"";
    assert_eq!(
        problems(from, to),
        ["sets[2].abstain.id: label id `no_religion` names religion"]
    );
}

#[test]
fn a_sensitive_definition_is_a_warning() {
    for (from, to, problem) in [
        (
            "Shows a naked person.",
            "Shows naked Children.",
            "sets[0].labels[1].definition: `children` names age",
        ),
        (
            "The posts are made by a program.",
            "Posts on cancer.",
            "sets[1].labels[1].definition: `cancer` names health",
        ),
        (
            "There is not enough to tell.",
            "Orientation is not clear.",
            "sets[2].abstain.definition: `orientation` names orientation",
        ),
    ] {
        assert_eq!(problems(from, to), [problem]);
    }
}

#[test]
fn a_sensitive_set_id_is_a_warning() {
    for (from, to, problem) in [
        (
            r#"id = "conduct""#,
            r#"id = "minors""#,
            "sets[0].id: set id `minors` names age",
        ),
        (
            r#"id = "signals""#,
            r#"id = "health""#,
            "sets[1].id: set id `health` names health",
        ),
    ] {
        assert_eq!(problems(from, to), [problem]);
    }
}
