use std::fs::Metadata;
use std::time::{Duration, SystemTime};

pub(crate) trait MetadataExt {
    /// Whether this is a plain file at least `age` old. One that can't be
    /// dated isn't.
    fn is_file_aged(&self, age: Duration) -> bool;
}

impl MetadataExt for Metadata {
    fn is_file_aged(&self, age: Duration) -> bool {
        self.is_file()
            && self
                .modified()
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .is_some_and(|old| old >= age)
    }
}
