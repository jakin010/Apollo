mod idle;
mod inference_service;
mod staged_upload;
#[cfg(test)]
mod tests;

pub use inference_service::{InferenceService, inference_service};
