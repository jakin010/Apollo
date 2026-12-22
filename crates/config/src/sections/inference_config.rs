use serde::{Deserialize, Serialize};

/// `[inference]` — how models compute, whatever device they run on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct InferenceConfig {
    /// Threads the CPU work runs on (the rayon pool and its matrix
    /// multiplications); at least 1. Unset, the count `RAYON_NUM_THREADS`
    /// or `CANDLE_NUM_THREADS` sets, else one per core; set, it wins over
    /// them. Read at startup only.
    pub cpu_threads: Option<usize>,
}
