//! What the tests read from an [`Engine`], and how they run work on one.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::{Classification, Input, MediaKind, ModelOutput, Task};
use apollo_storage::Storage;

use crate::testing::wait_terminal;
use crate::{Engine, Run, Submission};

impl Engine {
    /// Items accepted or resumed and not finished.
    pub(crate) fn in_flight(&self) -> usize {
        self.inner
            .in_flight
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Wait until the status shows no item in flight, failing the test after 5 s.
    pub(crate) async fn in_flight_drops_to_zero(&self) {
        for _ in 0..200 {
            if self.status().await.items_in_flight == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("in_flight never returned to 0");
    }

    /// Whether the run of `id` has lost its claim, or stopped for want of a
    /// renewal; `None` when there is none.
    pub(crate) fn run_lost(&self, id: &str) -> Option<bool> {
        self.inner.runs.lock().unwrap().get(id).map(|r| r.lost())
    }

    pub(crate) fn cache_hits(&self) -> u64 {
        self.inner
            .metrics
            .cache_hits
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// A staged upload named `name`; its content is not an image.
    pub(crate) fn staged_upload(&self, name: &str) -> PathBuf {
        let path = self.ensure_upload_dir().unwrap().join(name);
        std::fs::write(&path, b"bytes").unwrap();
        path
    }

    /// A new upload of `bytes` in this engine's upload directory, as an
    /// inline-bytes `Classify` stages it.
    pub(crate) fn stage(&self, bytes: &[u8]) -> PathBuf {
        let path = self
            .ensure_upload_dir()
            .unwrap()
            .join(format!("{}.bin", uuid::Uuid::new_v4()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// An image upload of `bytes`, staged for this engine.
    pub(crate) fn upload(&self, bytes: &[u8]) -> Input {
        Input::Bytes {
            path: self.stage(bytes),
            kind: MediaKind::Image,
        }
    }

    /// Run `run` on `input`, and the task once it finished.
    pub(crate) async fn run_to_end(
        &self, storage: &Arc<dyn Storage>, input: Input, run: Run,
    ) -> Task {
        let submission = Submission {
            input,
            run,
            metadata: Default::default(),
            request_id: None,
            content_hash: None,
        };
        let id = self.submit(submission, None).await.unwrap().id;
        wait_terminal(storage, &id).await
    }

    /// Classify `input` with `hash`, and the category names it answered.
    pub(crate) async fn classify_hash(
        &self, storage: &Arc<dyn Storage>, input: Input,
    ) -> Vec<String> {
        self.classify_hash_output(storage, input)
            .await
            .predictions
            .iter()
            .map(|p| p.name.clone())
            .collect()
    }

    /// Classify `input` with `hash`, and its classification.
    pub(crate) async fn classify_hash_output(
        &self, storage: &Arc<dyn Storage>, input: Input,
    ) -> Classification {
        let submission = Submission {
            input,
            run: Run::hash_only(),
            metadata: Default::default(),
            request_id: None,
            content_hash: None,
        };
        let id = self.submit(submission, None).await.unwrap().id;
        let deadline = Instant::now() + Duration::from_secs(10);
        let task = loop {
            let task = storage.get_task(&id).await.unwrap().unwrap();
            if task.state.is_terminal() {
                break task;
            }
            assert!(Instant::now() < deadline, "{id} didn't finish");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        match &task.items[0].results["hash"].output {
            Some(ModelOutput::Classification(c)) => c.clone(),
            other => panic!("no classification: {other:?} in {task:?}"),
        }
    }

    /// Run `task` as resumed work (the way `recover` starts it), to its end: the
    /// run claims it first, if it still may (otherwise its claim is one nobody
    /// stored, and its writes are fenced out).
    pub(crate) async fn run_resumed(&self, task: Task) {
        let token = uuid::Uuid::new_v4().to_string();
        let sent = Instant::now();
        let _ = self
            .inner
            .storage
            .claim_task(
                &task.id,
                &self.lease(&token),
                apollo_storage::ClaimMode::Force,
                Duration::ZERO,
            )
            .await
            .unwrap();
        let run = self.register(&task.id, token, sent).unwrap();
        let reservations = task
            .items
            .iter()
            .map(|item| self.reserve_resumed(&item.models))
            .collect();
        self.run_task(task, run, reservations).await;
    }
}

impl Run {
    /// The model `hash` alone.
    pub(crate) fn hash_only() -> Self {
        Self::Models(vec!["hash".into()])
    }
}

impl Submission {
    /// A submission that fails its fetch at once (local files are refused), so
    /// its task finishes without a model or the network.
    pub(crate) fn local_file() -> Self {
        Self {
            input: Input::Image(apollo_domain::Url {
                main: "file:///nonexistent/apollo-test.png".into(),
                fallback: None,
            }),
            run: Run::Models(vec!["nsfw".into()]),
            metadata: Default::default(),
            request_id: None,
            content_hash: None,
        }
    }

    /// An image download from `url`, run through `nsfw`.
    pub(crate) fn image_at(url: &str) -> Self {
        Self {
            input: Input::Image(apollo_domain::Url {
                main: url.into(),
                fallback: None,
            }),
            ..Self::local_file()
        }
    }

    /// The staged upload at `path`, as an image.
    pub(crate) fn uploaded(path: &Path) -> Self {
        Self {
            input: Input::Bytes {
                path: path.to_path_buf(),
                kind: MediaKind::Image,
            },
            ..Self::local_file()
        }
    }
}
