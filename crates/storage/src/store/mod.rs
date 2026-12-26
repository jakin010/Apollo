//! The store: one trait per concern, combined by [`Storage`].

mod auth;
mod blocklist;
mod cache;
mod judgement;
mod lease;
mod line;
mod node;
mod open;
mod outbox;
mod result;
mod revision;
mod sample;
mod storage;
mod subject;
mod subject_secret;
mod task;
mod task_input;
mod task_ref;

pub use auth::AuthStore;
pub use blocklist::BlocklistStore;
pub use cache::CacheStore;
pub use judgement::JudgementStore;
pub use lease::LeaseStore;
pub use line::LineStore;
pub use node::NodeStore;
pub use open::{connect_shared, open, open_as};
pub use outbox::OutboxStore;
pub use result::ResultStore;
pub use revision::RevisionStore;
pub use sample::SampleStore;
pub use storage::Storage;
pub use subject::SubjectStore;
pub use subject_secret::SubjectSecretStore;
pub use task::TaskStore;
pub use task_input::TaskInputStore;
pub use task_ref::TaskRefStore;
