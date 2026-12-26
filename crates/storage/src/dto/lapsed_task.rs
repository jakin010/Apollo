use apollo_domain::subject::JudgeName;
use apollo_domain::task::TaskKind;

use super::HeldClaim;

/// A task whose holder stopped renewing its claim. Whoever frees it asks again:
/// the holder may have renewed since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LapsedTask {
    pub claim: HeldClaim,
    pub kind: TaskKind,
    /// The judge of a Judge task.
    pub judge: Option<JudgeName>,
    pub revision: String,
}
