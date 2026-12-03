//! What bounds the work in progress: the process's memory use and the
//! priority admission gate.

pub(crate) mod memory;
mod priority_gate;

pub(crate) use priority_gate::{GatePermit, PriorityGate};
