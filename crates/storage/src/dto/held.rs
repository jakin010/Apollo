/// A claim this process holds.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Held {
    pub task_id: String,
    pub token: String,
}
