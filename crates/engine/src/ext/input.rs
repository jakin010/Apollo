use apollo_domain::{Input, Url};

pub(crate) trait InputExt {
    /// The fetchable URL of an input, if any (used as the cache's url key).
    fn url(&self) -> Option<&Url>;
}

impl InputExt for Input {
    fn url(&self) -> Option<&Url> {
        match self {
            Input::Image(u) | Input::Video(u) | Input::Audio(u) => Some(u),
            Input::Text(_) | Input::Bytes { .. } => None,
        }
    }
}
