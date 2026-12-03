use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Memory {
    /// Memory the server process is using: `phys_footprint` on macOS (includes
    /// Metal GPU buffers), resident set size elsewhere. Older servers sent it
    /// as `rss_bytes`.
    #[serde(alias = "rss_bytes")]
    pub used_bytes: Option<u64>,
    pub limit_bytes: Option<u64>,
}
