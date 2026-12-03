//! The [`Storage`] trait, and opening the configured database.

mod open;
mod storage;

pub use open::{connect_shared, open};
pub use storage::Storage;
