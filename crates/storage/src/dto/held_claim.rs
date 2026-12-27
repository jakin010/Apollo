use apollo_domain::place::Place;

use crate::Holder;

/// A claim somebody holds, with what freeing it asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldClaim {
    pub task_id: String,
    pub token: String,
    /// `None` when the stored text names no holder. The claim counts all the
    /// same.
    pub holder: Option<Holder>,
    /// Where the task ran.
    pub place: Place,
    /// Crashes in a row without progress, before this claim.
    pub attempts: u32,
    /// The holder has the task and began.
    pub started: bool,
    /// Something was stored under this claim.
    pub progressed: bool,
}
