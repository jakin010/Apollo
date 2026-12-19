//! Today's status types, which the legacy `Engine::status` builds, until
//! Step 7 swaps the crate root to the new ones and deletes this module.

mod engine_status;
mod model_status;

// What the moved files name through `super`.
use super::{BlocklistStatus, StoredCounts};

pub use engine_status::EngineStatus;
pub use model_status::ModelStatus;
