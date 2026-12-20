//! Per-model batching workers of the new engine.
//!
//! Each enabled model gets one dedicated OS thread that owns the model's
//! resident weights and its own handle of the model's device, opened when the
//! worker starts. The async side submits [`Job`](job::Job)s over a channel,
//! each carrying the [`CancelToken`](apollo_domain::cancel::CancelToken) of
//! the run it belongs to; the thread loads the model lazily on first use (or
//! at startup when the model is pinned with `keep_in_memory`), serves requests
//! with no-wait-window dynamic batching (pending inputs are merged up to the
//! model's batch size into a single forward pass), and unloads the model after
//! an idle period unless it is pinned.
//!
//! Loading is a separate job ([`ModelHandle::ensure_loaded`]) so callers can
//! wait for a cold model without that wait counting against the
//! per-classification timeout. A panic inside the model (load or forward
//! pass) is caught: waiters get an error, the possibly-corrupt model is
//! dropped, and the next job reloads it; the worker thread itself never dies.
//!
//! A job whose token has fired is answered with `EngineError::Cancelled`
//! without running. A batch of one job hands its token to the model's
//! cancellable entry point (OCR bands, text windows); a batch merged from
//! several jobs runs to its end, and each job whose token fired meanwhile is
//! answered as cancelled.

mod input_shape;
mod job;
mod model_handle;
mod output;
mod registry;
mod resolved_device;
mod worker;
mod worker_env;
mod worker_spec;

#[cfg(test)]
mod tests;

pub(crate) use input_shape::InputShape;
pub(crate) use model_handle::ModelHandle;
pub(crate) use registry::Registry;
pub(crate) use resolved_device::ResolvedDevice;
pub(crate) use worker_env::{LoadHook, WorkerEnv};
pub(crate) use worker_spec::{Loader, WorkerSpec};
