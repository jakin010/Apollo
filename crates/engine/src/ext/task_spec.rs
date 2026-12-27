use apollo_domain::Input;
use apollo_storage::TaskSpec;

pub(crate) trait TaskSpecExt {
    /// How it is tied to the main that can read it, as in "the input was
    /// uploaded to `main-a`".
    fn tie(&self) -> &'static str;
}

impl TaskSpecExt for TaskSpec {
    fn tie(&self) -> &'static str {
        match self {
            Self::Input(Input::Bytes { .. }) => "was uploaded to",
            Self::Input(_) | Self::Subject(_) => "names a local file on",
        }
    }
}
