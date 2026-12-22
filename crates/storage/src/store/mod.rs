//! The store: one trait per concern, combined by [`Storage`].

mod auth;
mod blocklist;
mod cache;
mod lease;
mod open;
mod outbox;
mod result;
mod revision;
mod sample;
mod storage;
mod task;
mod task_input;

pub use auth::AuthStore;
pub use blocklist::BlocklistStore;
pub use cache::CacheStore;
pub use lease::LeaseStore;
pub use open::{connect_shared, open};
pub use outbox::OutboxStore;
pub use result::ResultStore;
pub use revision::RevisionStore;
pub use sample::SampleStore;
pub use storage::Storage;
pub use task::TaskStore;
pub use task_input::TaskInputStore;
