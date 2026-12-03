//! Per-model batching worker.
//!
//! Each enabled model gets one dedicated OS thread that owns the model's resident
//! weights. The async control plane submits [`Job`](job::Job)s over a channel; the thread
//! loads the model lazily on first use (or at startup when the model is pinned
//! with `keep_in_memory`), serves requests with no-wait-window dynamic batching
//! (pending images are merged up to the model's batch size into a single forward
//! pass), and unloads the model after an idle period unless it is pinned.
//!
//! Loading is a separate job ([`ModelHandle::ensure_loaded`]) so callers can wait
//! for a cold model without that wait counting against the per-classification
//! timeout. A panic inside the model (load or forward pass) is caught: waiters get
//! an error, the possibly-corrupt model is dropped, and the next job reloads it —
//! the worker thread itself never dies.
//!
//! Video inputs are handled one frame at a time through this same image path
//! (the scheduler samples frames and submits them as ordinary image jobs); there
//! is no separate whole-clip path. Text models take text jobs the same way, and
//! models that read text (OCR) take image jobs and answer with the text.

mod input_shape;
mod job;
mod model_handle;
mod output;
mod worker;
mod worker_spec;

#[cfg(test)]
mod tests;

pub(crate) use input_shape::InputShape;
pub(crate) use model_handle::ModelHandle;
pub(crate) use worker_spec::{Loader, WorkerSpec};
