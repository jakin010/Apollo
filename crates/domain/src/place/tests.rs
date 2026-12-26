use super::{Place, RunOn, ServerName};

const RESERVED: [&str; 4] = ["main", "any", "prefer", "only"];

fn name(name: &str) -> ServerName {
    name.parse().unwrap()
}

#[test]
fn a_place_reads_back_from_its_text_and_reserved_names_are_refused() {
    for (place, text) in [
        (Place::Any, "any"),
        (Place::Main, "main"),
        (Place::Prefer(name("gpu")), "prefer:gpu"),
        (Place::Only(name("gpu-1.a_B")), "only:gpu-1.a_B"),
        // Only the whole word is reserved.
        (Place::Only(name("main-a")), "only:main-a"),
        (Place::Prefer(name("Any")), "prefer:Any"),
    ] {
        assert_eq!(place.to_string(), text);
        assert_eq!(text.parse::<Place>().unwrap(), place);
        let json = serde_json::to_string(&place).unwrap();
        assert_eq!(json, format!("\"{text}\""));
        assert_eq!(serde_json::from_str::<Place>(&json).unwrap(), place);
    }
    for word in RESERVED {
        let error = word.parse::<ServerName>().unwrap_err().to_string();
        assert_eq!(
            error,
            format!(
                "place or server name `{word}` is invalid: \
                 `main`, `any`, `prefer` and `only` are reserved"
            )
        );
        for rule in ["prefer", "only"] {
            let text = format!("{rule}:{word}");
            let error = text.parse::<Place>().unwrap_err().to_string();
            assert!(error.starts_with(&format!("place `{text}` is invalid: ")));
            assert!(error.contains("reserved"), "{error}");
        }
    }
    for text in [
        "", "gpu", "Any", " any", "any:", "any:gpu", "main:gpu", "prefer", "only", "never:gpu",
        "prefer:", "only:a b", "only:a:b",
    ] {
        let error = text.parse::<Place>().unwrap_err().to_string();
        assert!(
            error.starts_with(&format!("place `{text}` is invalid: ")),
            "{error}"
        );
    }
}

#[test]
fn a_run_on_reads_back_from_its_text() {
    for (rule, text) in [
        (RunOn::Prefer(name("gpu")), "prefer:gpu"),
        (RunOn::Only(name("gpu-1")), "only:gpu-1"),
        (RunOn::OnlyMain, "only:main"),
    ] {
        assert_eq!(rule.to_string(), text);
        assert_eq!(text.parse::<RunOn>().unwrap(), rule);
    }
    for text in [
        "", "any", "main", "gpu", "only", "prefer:", "prefer:main", "prefer:any", "only:any",
        "only:only", "only:a b", "main:gpu",
    ] {
        let error = text.parse::<RunOn>().unwrap_err().to_string();
        assert!(
            error.starts_with(&format!("`run_on` rule `{text}` is invalid: ")),
            "{error}"
        );
    }
}

#[test]
fn a_server_name_follows_the_rule_of_names() {
    for text in ["", "a/b", "caf\u{e9}", &"n".repeat(65)] {
        let error = text.parse::<ServerName>().unwrap_err().to_string();
        assert_eq!(
            error,
            format!(
                "place or server name `{text}` is invalid: \
                 use 1 to 64 letters, digits, `.`, `_` or `-`"
            )
        );
    }
}
