/// The task a submission resulted in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submitted {
    pub id: String,
    /// The submission's `request_id` matched an earlier task, which is
    /// returned instead of creating one (the submission's input is unused).
    pub existing: bool,
}
