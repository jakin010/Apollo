/// One memory budget: a pool the models' memory comes from, its limit and
/// what it holds now. Shown only; nothing is admitted against it in M1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BudgetStatus {
    /// `unified` (Apple Silicon), `cpu`, or `cuda:N`.
    pub(crate) name: String,
    /// `[app].max_memory` capped by the RAM, the RAM when it is 0, or a CUDA
    /// device's total memory; `None` when it can't be read.
    pub(crate) limit_bytes: Option<u64>,
    /// The process's `phys_footprint` on macOS (unified, and cpu on an Intel
    /// Mac) or its resident set size on Linux (cpu), or the CUDA device's
    /// total minus free memory, which counts other processes too.
    pub(crate) footprint_bytes: Option<u64>,
    /// The unified budget's Metal part: what the Metal device has allocated.
    pub(crate) metal_bytes: Option<u64>,
    /// What the Metal part is held to: the device's
    /// `recommendedMaxWorkingSetSize`.
    pub(crate) metal_limit_bytes: Option<u64>,
    /// The models whose memory comes from it.
    pub(crate) models: Vec<String>,
}
