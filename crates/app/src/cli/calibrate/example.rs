use std::path::PathBuf;

use crate::cli::file_kind::FileKind;

/// One labelled example: a file and the labels (as written) it shows.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Example {
    pub(super) path: PathBuf,
    pub(super) kind: FileKind,
    pub(super) labels: Vec<String>,
}
