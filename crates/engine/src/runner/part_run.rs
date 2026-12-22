use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::sync::Arc;
use std::time::{Duration, Instant};

use apollo_domain::cancel::CancelToken;
use apollo_domain::plan::{Plan, Stage, Step, StepName};
use apollo_domain::slot::{Slot, Unit};
use apollo_domain::task::{StepResult, StepState};
use apollo_domain::{DecodedImage, Input, MediaKind, Modality, TaskError, Url};
use apollo_media::{DecodedImageExt, LocalMedia, MediaError};
use apollo_storage::dto::Update;
use tokio::sync::OnceCell;

use super::plan_run::RunEnd;
use super::retry::Retry;
use super::run_services::RunServices;
use super::scan::{Video, scan_seed};
use super::still_image::StillImage;
use crate::error::EngineError;
use crate::live::Live;

/// How often a download looks at its run's cancel token.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// One media part of a task: its input, fetched once when the first step
/// that reads it starts, and the results of its steps (its slots).
pub(super) struct PartRun<'a> {
    unit: Unit,
    input: &'a Input,
    live: &'a Live,
    /// Where the server stages uploads: an upload anywhere else is refused.
    uploads: &'a Path,
    cancel: &'a CancelToken,
    /// Counts fetches, and the ones that failed.
    services: &'a RunServices,
    /// Places the `random` frames of every scan of this part.
    seed: u64,
    /// The fetch's outcome, and the retries it took.
    fetched: OnceCell<(Result<Fetched, TaskError>, u32)>,
    slots: BTreeMap<StepName, StepResult>,
}

/// A part's content, fetched and decoded (or probed), with the BLAKE3 of its
/// bytes (lowercase hex), and whether a URL's bytes came from its fallback.
pub(super) enum Fetched {
    Image {
        still: StillImage,
        content_hash: String,
        used_fallback: bool,
    },
    Text {
        text: Arc<str>,
        content_hash: String,
    },
    /// Without a hash when the file couldn't be hashed.
    Video {
        video: Video,
        content_hash: Option<String>,
        used_fallback: bool,
    },
}

impl Fetched {
    pub(super) fn content_hash(&self) -> Option<&str> {
        match self {
            Self::Image { content_hash, .. } | Self::Text { content_hash, .. } => {
                Some(content_hash)
            }
            Self::Video { content_hash, .. } => content_hash.as_deref(),
        }
    }

    /// Whether the bytes came from the URL's fallback, not its `main`.
    pub(super) fn used_fallback(&self) -> bool {
        match self {
            Self::Image { used_fallback, .. } | Self::Video { used_fallback, .. } => *used_fallback,
            Self::Text { .. } => false,
        }
    }
}

impl<'a> PartRun<'a> {
    /// Part `unit` of task `task_id`'s `input`.
    pub(super) fn new(
        task_id: &str, unit: Unit, input: &'a Input, live: &'a Live, uploads: &'a Path,
        cancel: &'a CancelToken, services: &'a RunServices,
    ) -> Self {
        // A field is text, which has no frames to place: its seed is never read.
        let (Unit::Part(index) | Unit::Field(index)) = unit;
        Self {
            unit,
            input,
            live,
            uploads,
            cancel,
            services,
            seed: scan_seed(task_id, index),
            fetched: OnceCell::new(),
            slots: BTreeMap::new(),
        }
    }

    /// A queued result of `step` in this part.
    pub(super) fn queued(&self, step: &Step) -> StepResult {
        StepResult::queued(
            self.unit,
            step.name.clone(),
            step.model.clone(),
            step.from.clone(),
        )
    }

    /// `step`'s result in this part as running.
    pub(super) fn running(&self, step: &Step) -> StepResult {
        let mut result = self.queued(step);
        result.state = StepState::Running;
        result
    }

    /// Keeps the finished results of this part's steps that an earlier run
    /// stored, so they are not run again and later steps read their values.
    /// Slots of steps the plan doesn't have are left out.
    pub(super) fn resume(&mut self, plan: &Plan, stored: Vec<(Slot, Update)>) {
        for (slot, update) in stored {
            let Slot::Unit { unit, step: name } = slot;
            let Some(step) = plan.step(&name) else {
                continue;
            };
            if unit != self.unit || !update.state.is_finished() || update.model != step.model {
                continue;
            }
            let mut result = self.queued(step);
            result.state = update.state;
            result.value = update.value;
            result.triggered = update.triggered;
            result.content_hash = update.content_hash;
            result.low_quality = update.low_quality;
            result.mr1 = update.mr1;
            result.complete = update.complete;
            result.basis = update.basis;
            result.error = update.error;
            result.retries = update.retries;
            self.record(result);
        }
    }

    /// Whether the part is a video, by its input alone (without fetching
    /// it).
    pub(super) fn is_video(&self) -> bool {
        self.input.modality() == Modality::Video
    }

    pub(super) fn result(&self, step: &StepName) -> Option<&StepResult> {
        self.slots.get(step)
    }

    pub(super) fn is_finished(&self, step: &StepName) -> bool {
        self.result(step)
            .is_some_and(|result| result.state.is_finished())
    }

    pub(super) fn record(&mut self, result: StepResult) {
        self.slots.insert(result.step.clone(), result);
    }

    /// How the run ends after `stage`, when one of its steps (in plan order)
    /// was cancelled or failed, in this run or an earlier one: a finished
    /// slot keeps its result, so a failure stands.
    pub(super) fn stopped_in(&self, stage: &Stage) -> Option<RunEnd> {
        let results = || {
            stage
                .steps
                .iter()
                .filter_map(|step| self.result(&step.name))
        };
        if results().any(|result| result.state == StepState::Cancelled) {
            return Some(RunEnd::Cancelled);
        }
        results()
            .find(|result| result.state == StepState::Failed)
            .map(|result| {
                RunEnd::Failed(result.error.clone().unwrap_or_else(|| {
                    TaskError::internal(format!("step `{}` failed", result.step))
                }))
            })
    }

    /// The part's content, fetched on the first call. A transient failure
    /// is fetched again, up to `[app].max_retries` times. Every step that
    /// reads it shares the one fetch, and its failure. Each failed try is
    /// counted, unless a cancel stopped it.
    pub(super) async fn fetched(&self) -> Result<&Fetched, TaskError> {
        self.fetched
            .get_or_init(|| self.fetch_with_retries())
            .await
            .0
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The retries the part's fetch took: 0 before it ran.
    pub(super) fn fetch_retries(&self) -> u32 {
        self.fetched.get().map_or(0, |(_, retries)| *retries)
    }

    async fn fetch_with_retries(&self) -> (Result<Fetched, TaskError>, u32) {
        let mut retry = Retry::new(self.live.config.app.max_retries, self.cancel);
        loop {
            let error = match self.fetch().await {
                Ok(fetched) => return (Ok(fetched), retry.made()),
                Err(error) => error,
            };
            if matches!(error, EngineError::Cancelled) {
                return (Err(error.to_fetch_error()), retry.made());
            }
            self.services.fetch_failed(error.is_transient());
            if retry.again(error.is_transient()).await {
                tracing::warn!(
                    unit = ?self.unit, retry = retry.made(), error = %error,
                    "fetch failed; trying again"
                );
                continue;
            }
            let error = if self.cancel.is_cancelled() {
                EngineError::Cancelled
            } else {
                error
            };
            return (Err(error.to_fetch_error()), retry.made());
        }
    }

    /// Whether the part's content was fetched from its URL's fallback. False
    /// before a fetch, or when it failed.
    pub(super) fn used_fallback(&self) -> bool {
        self.fetched
            .get()
            .is_some_and(|(fetched, _)| fetched.as_ref().is_ok_and(Fetched::used_fallback))
    }

    /// Download (with fallback) or read the upload, then decode an image,
    /// probe a video or check a text. A cancel ends a download at once; a
    /// decode, probe or hash runs to its end.
    async fn fetch(&self) -> Result<Fetched, EngineError> {
        match self.input {
            Input::Image(url) => self.image(self.download(url).await?).await,
            Input::Text(text) => self.text(Arc::from(text.as_str())),
            Input::Bytes { path, kind } => {
                if !self.is_staged_upload(path) {
                    return Err(EngineError::Media(MediaError::Refused(format!(
                        "{} is not an upload this server staged",
                        path.display()
                    ))));
                }
                let media = LocalMedia::adopt(path.clone());
                match kind {
                    MediaKind::Image => self.image(media).await,
                    MediaKind::Text => {
                        let text = blocking(move || {
                            String::from_utf8(media.read_bytes()?).map_err(|_| {
                                MediaError::Decode("the uploaded text is not UTF-8".into())
                            })
                        })
                        .await?;
                        self.text(text.into())
                    }
                    MediaKind::Video => self.video(media).await,
                    MediaKind::Audio => Err(EngineError::audio_unsupported()),
                }
            }
            Input::Video(url) => self.video(self.download(url).await?).await,
            Input::Audio(_) => Err(EngineError::audio_unsupported()),
        }
    }

    /// Whether `path` is a file directly in the upload folder. A task's
    /// upload path is read from the database, which other instances (or
    /// anyone who can write to it) share, so a file anywhere else is never
    /// read.
    fn is_staged_upload(&self, path: &Path) -> bool {
        path.parent() == Some(self.uploads)
            && matches!(path.components().next_back(), Some(Component::Normal(_)))
    }

    /// A text input, checked against `[limits].max_text`, and hashed.
    fn text(&self, text: Arc<str>) -> Result<Fetched, EngineError> {
        if let Some(max) = self.live.config.limits.max_text_bytes()
            && text.len() as u64 > max
        {
            return Err(EngineError::Media(MediaError::Decode(format!(
                "the text is {} bytes, over the {max}-byte limit ([limits].max_text)",
                text.len()
            ))));
        }
        let content_hash = blake3_hex(text.as_bytes());
        Ok(Fetched::Text { text, content_hash })
    }

    /// A URL input, with its fallback, its time and size counted. A cancel
    /// drops the download, which closes its connection and removes what it
    /// had stored.
    async fn download(&self, url: &Url) -> Result<LocalMedia, EngineError> {
        let started = Instant::now();
        let media = self.download_until_cancelled(url).await?;
        let bytes = std::fs::metadata(media.path()).map_or(0, |meta| meta.len());
        self.services.fetched(bytes, started.elapsed());
        Ok(media)
    }

    async fn download_until_cancelled(&self, url: &Url) -> Result<LocalMedia, EngineError> {
        let download = LocalMedia::fetch(url, &self.live.fetch_limits);
        tokio::pin!(download);
        let mut poll = tokio::time::interval(CANCEL_POLL);
        loop {
            if self.cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            tokio::select! {
                // Both can land together; the cancel wins.
                media = &mut download => {
                    if self.cancel.is_cancelled() {
                        return Err(EngineError::Cancelled);
                    }
                    return Ok(media?);
                }
                _ = poll.tick() => {}
            }
        }
    }

    /// `media` decoded as an image, and the hash of its bytes.
    async fn image(&self, media: LocalMedia) -> Result<Fetched, EngineError> {
        let max_pixels = self.live.max_pixels;
        let used_fallback = media.used_fallback();
        let (image, content_hash) = blocking(move || {
            let bytes = media.read_bytes()?;
            let content_hash = blake3_hex(&bytes);
            Ok((DecodedImage::decode(&bytes, max_pixels)?, content_hash))
        })
        .await?;
        Ok(Fetched::Image {
            still: StillImage::new(image),
            content_hash,
            used_fallback,
        })
    }

    /// `media` probed as a video, and the hash of the file.
    async fn video(&self, media: LocalMedia) -> Result<Fetched, EngineError> {
        let used_fallback = media.used_fallback();
        let (video, content_hash) = Video::open(media, self.live, self.seed).await?;
        Ok(Fetched::Video {
            video,
            content_hash,
            used_fallback,
        })
    }
}

/// Runs file I/O or a decode off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, MediaError> + Send + 'static,
) -> Result<T, EngineError> {
    let done = tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| EngineError::Join(e.to_string()))?;
    Ok(done?)
}

/// Lowercase-hex BLAKE3 of `bytes`.
pub(super) fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}
