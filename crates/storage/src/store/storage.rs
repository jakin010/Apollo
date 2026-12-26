use super::{
    AuthStore, BlocklistStore, CacheStore, JudgementStore, LeaseStore, NodeStore, OutboxStore,
    ResultStore, RevisionStore, SampleStore, SubjectSecretStore, SubjectStore, TaskInputStore,
    TaskRefStore, TaskStore,
};

/// Every concern of the store in one trait, implemented for each type that
/// implements them all.
pub trait Storage:
    TaskStore
    + TaskInputStore
    + TaskRefStore
    + JudgementStore
    + SubjectStore
    + SubjectSecretStore
    + RevisionStore
    + ResultStore
    + SampleStore
    + LeaseStore
    + NodeStore
    + OutboxStore
    + CacheStore
    + BlocklistStore
    + AuthStore
{
}

impl<S> Storage for S where
    S: TaskStore
        + TaskInputStore
        + TaskRefStore
        + JudgementStore
        + SubjectStore
        + SubjectSecretStore
        + RevisionStore
        + ResultStore
        + SampleStore
        + LeaseStore
        + NodeStore
        + OutboxStore
        + CacheStore
        + BlocklistStore
        + AuthStore
{
}
