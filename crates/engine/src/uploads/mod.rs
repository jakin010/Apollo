//! Content sent with a request, staged to a file before its task is stored.
//!
//! - `uploads`       — [`Uploads`]: the private folder uploads are staged in
//! - `upload`        — [`Upload`]: one upload being written, hashed on the way
//! - `staged_upload` — [`StagedUpload`]: a written upload, checked against
//!   what the request expected, removed unless a task keeps it

mod staged_upload;
mod upload;
mod uploads;

#[cfg(test)]
mod tests;

pub(crate) use staged_upload::StagedUpload;
pub(crate) use upload::Upload;
pub(crate) use uploads::Uploads;
