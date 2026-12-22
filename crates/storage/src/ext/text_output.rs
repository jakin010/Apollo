use std::collections::BTreeSet;

use apollo_domain::{TextOutput, Value};

pub(crate) trait TextOutputExt {
    /// The [`TextOutput::content_hashes`] of a stored result (`output_json`).
    /// One that doesn't parse, or isn't text, has none.
    fn stored_content_hashes(output_json: &str) -> BTreeSet<String>;
}

impl TextOutputExt for TextOutput {
    fn stored_content_hashes(output_json: &str) -> BTreeSet<String> {
        match serde_json::from_str::<Value>(output_json) {
            Ok(Value::Text(text)) => text.content_hashes(),
            _ => BTreeSet::new(),
        }
    }
}
