use super::{
    AuthStore, BlocklistStore, CacheStore, LeaseStore, OutboxStore, ResultStore, RevisionStore,
    SampleStore, TaskInputStore, TaskStore,
};

/// Every concern of the store in one trait, implemented for each type that
/// implements them all.
pub trait Storage:
    TaskStore
    + TaskInputStore
    + RevisionStore
    + ResultStore
    + SampleStore
    + LeaseStore
    + OutboxStore
    + CacheStore
    + BlocklistStore
    + AuthStore
{
}

impl<S> Storage for S where
    S: TaskStore
        + TaskInputStore
        + RevisionStore
        + ResultStore
        + SampleStore
        + LeaseStore
        + OutboxStore
        + CacheStore
        + BlocklistStore
        + AuthStore
{
}
