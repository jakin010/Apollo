use std::sync::Mutex;
use std::time::Duration;

use apollo_domain::Input;
use apollo_domain::plan::Plan;
use apollo_domain::slot::Slot;
use apollo_domain::task::Task;
use apollo_domain::value::Sample;
use apollo_storage::dto::Update;
use apollo_storage::store::Storage;
use apollo_storage::{ClaimMode, Fence, Lease, StorageError};
use async_trait::async_trait;

use super::fixture::{TOKEN, lease};
use crate::error::EngineError;
use crate::runner::claimed_task::ClaimedTask;
use crate::runner::run_store::{RunStore, Written};

/// A [`ClaimedTask`] under [`TOKEN`] that records each call a run makes, in
/// order, as a line: `plan`, `write first=done other=done`, `samples vit`,
/// `append_samples vit 0 1` (the samples' indices).
pub(super) struct RecordedStore<'a> {
    inner: ClaimedTask<'a>,
    store: &'a dyn Storage,
    task: &'a Task,
    calls: Mutex<Vec<String>>,
    taken_over_at: Option<&'static str>,
    failing: Option<&'static str>,
}

impl<'a> RecordedStore<'a> {
    pub(super) fn new(store: &'a dyn Storage, task: &'a Task) -> Self {
        Self {
            inner: ClaimedTask::new(store, task, Fence::Claim(TOKEN)),
            store,
            task,
            calls: Mutex::default(),
            taken_over_at: None,
            failing: None,
        }
    }

    /// Another instance takes the task over just before the call `line`.
    pub(super) fn taken_over_at(mut self, line: &'static str) -> Self {
        self.taken_over_at = Some(line);
        self
    }

    /// The call `line` fails, as when the database drops the connection.
    pub(super) fn failing(mut self, line: &'static str) -> Self {
        self.failing = Some(line);
        self
    }

    pub(super) fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    async fn record(&self, line: String) -> Result<(), EngineError> {
        let taken_over = self.taken_over_at == Some(line.as_str());
        let fails = self.failing == Some(line.as_str());
        self.calls.lock().unwrap().push(line);
        if taken_over {
            let other = Lease {
                token: "claim-2",
                ..lease()
            };
            let claimed = self
                .store
                .claim_task(&self.task.id, &other, ClaimMode::Force, Duration::ZERO)
                .await?;
            assert!(claimed.is_some());
        }
        if fails {
            return Err(StorageError::Surreal("Connection reset".into()).into());
        }
        Ok(())
    }
}

#[async_trait]
impl RunStore for RecordedStore<'_> {
    fn label(&self) -> &str {
        self.inner.label()
    }

    async fn input(&self) -> Result<Input, EngineError> {
        self.record("input".into()).await?;
        self.inner.input().await
    }

    async fn plan(&self) -> Result<Plan, EngineError> {
        self.record("plan".into()).await?;
        self.inner.plan().await
    }

    async fn results(&self) -> Result<Vec<(Slot, Update)>, EngineError> {
        self.record("results".into()).await?;
        self.inner.results().await
    }

    async fn write(&self, updates: &[(Slot, Update)]) -> Result<Written, EngineError> {
        let slots: Vec<String> = updates
            .iter()
            .map(|(Slot::Unit { step, .. }, update)| format!("{step}={}", update.state.as_str()))
            .collect();
        self.record(format!("write {}", slots.join(" "))).await?;
        self.inner.write(updates).await
    }

    async fn samples(&self, slot: &Slot) -> Result<Vec<(Sample, Option<String>)>, EngineError> {
        let Slot::Unit { step, .. } = slot;
        self.record(format!("samples {step}")).await?;
        self.inner.samples(slot).await
    }

    async fn append_samples(
        &self, slot: &Slot, mr1: &str, samples: &[Sample],
    ) -> Result<Written, EngineError> {
        let indices: Vec<String> = samples.iter().map(|s| s.index.to_string()).collect();
        let Slot::Unit { step, .. } = slot;
        let line = format!("append_samples {step} {}", indices.join(" "));
        self.record(line).await?;
        self.inner.append_samples(slot, mr1, samples).await
    }
}
