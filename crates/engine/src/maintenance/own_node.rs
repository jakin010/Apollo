use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use apollo_storage::StorageError;
use apollo_storage::dto::{Node, NodeKind};
use apollo_storage::store::Storage;
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;

use super::known::Known;
use super::settings_hash::SettingsHash;
use crate::error::EngineError;
use crate::live::Live;
use crate::scheduler::Contact;

/// How often a main writes that it is there.
const EVERY: Duration = Duration::from_secs(10);

/// The wait before a write that failed is tried again.
const AGAIN: Duration = Duration::from_secs(1);

/// Another process that was seen under this main's name this lately may still
/// run.
const STILL_THERE: Duration = Duration::from_secs(30);

/// This main's row in `nodes`: that it is there, and what it can run.
pub(crate) struct OwnNode {
    store: Arc<dyn Storage>,
    contact: Arc<Contact>,
    live: Arc<RwLock<Arc<Live>>>,
    name: String,
    process: String,
    /// No call of the database is waited for longer.
    limit: Duration,
    /// Held through each write, so a stop comes after the last one, and through a
    /// change of the snapshot, so no write puts the one before back.
    writing: Mutex<Writing>,
    /// Woken when the write of a new snapshot failed.
    behind: Notify,
}

#[derive(Default)]
struct Writing {
    stopped: bool,
    /// The other process of this name that was logged last.
    other: Option<String>,
}

impl OwnNode {
    /// The row of the main `name`, whose `process` is new at each of its
    /// starts. It says what the snapshot in `live` can run at each write.
    pub(crate) fn new(
        store: Arc<dyn Storage>, contact: Arc<Contact>, live: Arc<RwLock<Arc<Live>>>, name: &str,
        process: &str, limit: Duration,
    ) -> Self {
        Self {
            store,
            contact,
            live,
            name: name.to_string(),
            process: process.to_string(),
            limit,
            writing: Mutex::default(),
            behind: Notify::new(),
        }
    }

    /// Writes the row for the first time. Fails with
    /// [`StorageError::DatabaseTooNew`] when a newer Apollo updated the
    /// database since this one opened it: that one looks for running mains
    /// before it updates, and may have looked before this row was there.
    pub(crate) async fn start(&self) -> Result<(), EngineError> {
        self.write().await?;
        if let Err(error) = self.call(self.store.check_form()).await {
            // A row that says it runs would keep the newer one from updating.
            self.stop().await;
            return Err(error);
        }
        Ok(())
    }

    /// Writes the row every 10 s at least from now on, until [`OwnNode::stop`],
    /// and every second while that fails.
    pub(crate) fn spawn(self: &Arc<Self>) -> JoinHandle<()> {
        let node = Arc::clone(self);
        tokio::spawn(async move {
            // A short lease needs word from the database more often.
            let every = EVERY.min(node.limit);
            let mut failed = false;
            loop {
                let wait = if failed { AGAIN.min(every) } else { every };
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = node.behind.notified() => {
                        failed = true;
                        continue;
                    }
                }
                if node.writing.lock().await.stopped {
                    return;
                }
                let written = node.write().await;
                if let Err(error) = &written
                    && !failed
                {
                    tracing::warn!(%error, "could not write that this main is there; trying again every second");
                }
                failed = written.is_err();
            }
        })
    }

    /// Writes the row now, unless it has stopped.
    pub(crate) async fn write(&self) -> Result<(), EngineError> {
        let mut writing = self.writing.lock().await;
        // Read under the lock: a reload may just have changed it.
        let live = self.live();
        self.write_for(&live, &mut writing).await
    }

    /// Puts `live` in force once the row says what it can run: another main ends
    /// waiting work whose model no row names. When that write fails, `live` is in
    /// force all the same and the write is tried again every second.
    pub(crate) async fn change_to(&self, live: Arc<Live>) {
        let mut writing = self.writing.lock().await;
        if let Err(error) = self.write_for(&live, &mut writing).await {
            tracing::warn!(%error, "could not write what this main can run now; trying again every second");
            self.behind.notify_one();
        }
        *self.live.write().unwrap_or_else(PoisonError::into_inner) = live;
    }

    async fn write_for(&self, live: &Live, writing: &mut Writing) -> Result<(), EngineError> {
        if writing.stopped {
            return Ok(());
        }
        self.look_for_another(writing).await;
        let node = self.node(live);
        self.call(self.store.put_node(&node)).await?;
        Ok(())
    }

    fn live(&self) -> Arc<Live> {
        Arc::clone(&self.live.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Marks the row as stopped, once the write going on is done, and writes no
    /// more. A failure is logged: the row then counts as gone 5 minutes after
    /// its last write.
    pub(crate) async fn stop(&self) {
        let mut writing = self.writing.lock().await;
        writing.stopped = true;
        if let Err(error) = self.mark_stopped().await {
            tracing::warn!(%error, "could not write that this main stops");
        }
    }

    async fn mark_stopped(&self) -> Result<(), EngineError> {
        let stop = || self.store.stop_node(&self.name, &self.process);
        if self.call(stop()).await? {
            return Ok(());
        }
        // A late write of an earlier process has the row.
        let node = self.node(&self.live());
        self.call(self.store.put_node(&node)).await?;
        self.call(stop()).await?;
        Ok(())
    }

    fn node(&self, live: &Live) -> Node {
        Node {
            name: self.name.clone(),
            kind: NodeKind::Main,
            process: self.process.clone(),
            room: None,
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            settings_hash: Some(SettingsHash::of(live).into_string()),
            address: None,
            models_json: Some(Known::of(live).to_json()),
        }
    }

    /// Logs another process that writes the same row, once for each. A row that
    /// can't be read hides it, and stops nothing.
    async fn look_for_another(&self, writing: &mut Writing) {
        let Ok(nodes) = self.call(self.store.nodes()).await else {
            return;
        };
        let other = nodes.into_iter().find(|seen| {
            seen.node.name == self.name
                && seen.node.kind == NodeKind::Main
                && seen.node.process != self.process
                && !seen.stopped
                && seen.unseen_for < STILL_THERE
        });
        if let Some(other) = other
            && writing.other.as_ref() != Some(&other.node.process)
        {
            tracing::warn!(
                main = %self.name, process = %other.node.process,
                "another process with this main's name was there less than 30 s ago; if it still runs, give one of them another `node_id`"
            );
            writing.other = Some(other.node.process);
        }
    }

    /// `call` within the limit. Its answer counts for the contact with the
    /// database.
    async fn call<T>(
        &self, call: impl Future<Output = Result<T, StorageError>>,
    ) -> Result<T, EngineError> {
        self.contact.call(self.limit, call).await
    }
}
