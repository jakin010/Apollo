use apollo_domain::place::Place;
use apollo_domain::subject::JudgeName;
use apollo_domain::task::{TaskKind, WorkClass};

/// A task of the line, as a look
/// ([`LineStore::waiting`](crate::LineStore::waiting)) saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingTask {
    pub id: String,
    pub kind: TaskKind,
    /// The judge of a Judge task.
    pub judge: Option<JudgeName>,
    pub revision: String,
    pub place: Place,
    pub class: WorkClass,
    /// Its position: when it was accepted, in the smallest unit of time the
    /// database keeps (milliseconds on SQLite, nanoseconds on SurrealDB).
    /// Callers only compare it with others of the same database, and give it
    /// back in a [`LineStart`](super::LineStart).
    pub queued_at: i64,
    /// Crashes in a row without progress. At 1 or more it runs alone.
    pub attempts: u32,
    /// The stored count of its changes. A take asks for the same one, so it
    /// fails when the task was taken, freed or moved since the look.
    pub changes: i64,
}

impl WaitingTask {
    /// How far a [`position`](crate::LineStore::position) is counted.
    pub const LAST_POSITION: u32 = 1000;
}
