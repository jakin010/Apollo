//! Prometheus metrics: counters and histograms recorded as work happens, plus
//! gauges read from the engine's live state, rendered in the Prometheus text
//! exposition format (version 0.0.4) by
//! [`Engine::metrics_text`](crate::Engine::metrics_text).
//!
//! Written by hand rather than with a metrics crate: a few atomics and mutexed
//! histograms cover what Apollo reports. Per-model metrics are keyed by model
//! name, so they keep counting when a reload replaces a model's worker.

mod counter_vec;
mod engine_metrics;
mod histogram;
mod list_metrics;
mod metrics;
mod model_device;
mod model_metrics;
mod writer;

#[cfg(test)]
mod tests;

pub(crate) use counter_vec::CounterVec;
pub(crate) use engine_metrics::EngineMetrics;
pub(crate) use histogram::Histogram;
pub(crate) use list_metrics::ListMetrics;
pub(crate) use metrics::Metrics;
pub(crate) use model_device::ModelDevice;
pub(crate) use model_metrics::ModelMetrics;
pub(crate) use writer::Writer;
