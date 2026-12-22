use std::collections::BTreeMap;
use std::time::SystemTime;

use apollo_config::ModelConfig;
use apollo_domain::plan::{Plan, StepName, ValueRef};
use apollo_domain::task::{StepResult, Task};
use apollo_domain::value::{Classification, Value};
use apollo_domain::{Input, Modality, OutputKind, SystemTimeExt};
use apollo_media::LocalMedia;
use apollo_storage::Fence;
use apollo_storage::store::Storage;

use super::part_run::{PartRun, blake3_hex};
use crate::live::Live;

/// The content cache of a task's run, for one part of its input or for a
/// judge's texts: model outputs by `(content_hash, model, sr1)`, and the
/// content a URL last resolved to. `sr1` is the model's settings revision in
/// the run's registry; a model without one (a `pdq` model whose list is in the
/// database, or one whose files couldn't be read) is never looked up or
/// stored. A value made from a video part's own content is a scan or timed
/// text, not what a still of the same bytes gives, so it is kept under its own
/// key, as before.
pub(super) struct ContentCache<'a> {
    store: &'a dyn Storage,
    live: &'a Live,
    task_id: &'a str,
    fence: Fence<'a>,
    /// Entries stored before this (unix seconds) are stale.
    fresh_after: i64,
    /// The BLAKE3 of the part's URL, when its content was downloaded from
    /// one that names the same content each time (not a local path).
    url_hash: Option<String>,
    /// Whether the part's own content is a video.
    video: bool,
}

/// What the cache keeps of a step's value once its result is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CacheWrite {
    /// The value, under the hash of what the step read, and the URL's hint.
    ValueAndHint,
    /// Only the URL's hint: the value came from the cache.
    HintOnly,
    /// Nothing: a scan that stopped early or resumed from stored frames.
    Nothing,
}

/// A step's value taken from the cache by the URL fast path, with the hash
/// of what it read (none for blank text, which isn't classified).
pub(super) struct UrlHit {
    pub(super) step: StepName,
    pub(super) value: Value,
    pub(super) content_hash: Option<String>,
}

impl<'a> ContentCache<'a> {
    /// The cache of `task`'s part with `input`: `None` when the config has
    /// no enabled `[cache]` or the task's profile uses none.
    pub(super) fn for_part(
        store: &'a dyn Storage, live: &'a Live, task: &'a Task, fence: Fence<'a>, input: &Input,
    ) -> Option<Self> {
        let texts = Self::for_texts(store, live, task, fence)?;
        let url_hash = match input {
            Input::Image(url) | Input::Video(url) if !LocalMedia::is_local_source(&url.main) => {
                Some(blake3_hex(url.main.as_bytes()))
            }
            _ => None,
        };
        Some(Self {
            url_hash,
            video: input.modality() == Modality::Video,
            ..texts
        })
    }

    /// The cache of the texts `task` screens, which have no media input:
    /// `None` as for [`ContentCache::for_part`].
    pub(super) fn for_texts(
        store: &'a dyn Storage, live: &'a Live, task: &'a Task, fence: Fence<'a>,
    ) -> Option<Self> {
        let config = live.config.cache.as_ref().filter(|cache| cache.enabled)?;
        if !task.profile.uses_cache() {
            return None;
        }
        let fresh_after = config.ttl_secs.map_or(0, |ttl| {
            SystemTime::now()
                .unix_secs()
                .saturating_sub(i64::try_from(ttl).unwrap_or(i64::MAX))
        });
        Some(Self {
            store,
            live,
            task_id: &task.id,
            fence,
            fresh_after,
            url_hash: None,
            video: false,
        })
    }

    /// The `sr1` part of the key of `label`'s values: on the part's own
    /// content (`own`), or on text an earlier step read. `None`: never
    /// cached.
    fn key(&self, label: &str, own: bool) -> Option<String> {
        let sr1 = self.live.workers.sr1(label)?;
        Some(if own && self.video {
            format!("{sr1}:video")
        } else {
            sr1.to_string()
        })
    }

    /// `label`'s value on the content hashed `content_hash` (the part's own
    /// content when `own`, else text an earlier step read), when it is
    /// cached, fresh, and the kind of value the model gives there now.
    pub(super) async fn lookup(&self, label: &str, own: bool, content_hash: &str) -> Option<Value> {
        let key = self.key(label, own)?;
        let model = self.live.config.models.get(label)?;
        match self
            .store
            .cache_lookup(content_hash, label, &key, self.fresh_after)
            .await
        {
            Ok(Some(value)) if self.fits(model, own, &value) => {
                tracing::debug!(task = %self.task_id, model = %label, "cache hit");
                Some(value)
            }
            // A label repointed at another kind of model keeps the old
            // outputs in the cache; those are not its results.
            Ok(Some(_)) => None,
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(task = %self.task_id, model = %label, %error, "cache lookup failed");
                None
            }
        }
    }

    /// The hits of [`ContentCache::lookup`] for each text hashed in
    /// `content_hashes`, by content hash, in one read. One entry that can't
    /// be read leaves the whole read without hits.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the judge's text screens call it")
    )]
    pub(super) async fn lookup_texts(
        &self, label: &str, content_hashes: &[String],
    ) -> BTreeMap<String, Value> {
        let (Some(key), Some(model)) = (self.key(label, false), self.live.config.models.get(label))
        else {
            return BTreeMap::new();
        };
        if content_hashes.is_empty() {
            return BTreeMap::new();
        }
        match self
            .store
            .cache_lookup_many(content_hashes, label, &key, self.fresh_after)
            .await
        {
            Ok(mut hits) => {
                hits.retain(|_, value| self.fits(model, false, value));
                tracing::debug!(
                    task = %self.task_id, model = %label, hits = hits.len(), "cache read for texts"
                );
                hits
            }
            Err(error) => {
                tracing::warn!(task = %self.task_id, model = %label, %error, "cache lookup failed");
                BTreeMap::new()
            }
        }
    }

    /// Stores `value` as `label`'s on text hashed `content_hash` (one an
    /// earlier step read, or one a judge screens), under the run's fence. Best-effort.
    pub(super) async fn store_text(&self, label: &str, content_hash: &str, value: &Value) {
        if let Some(key) = self.key(label, false) {
            self.store_value(label, &key, content_hash, value).await;
        }
    }

    /// Keeps what `write` says of `result`, once it is stored under the
    /// run's fence: its value under `(content_hash, model, sr1)`, and for a
    /// step that read the part's own content, the URL's hint to that
    /// content. The hint names `main`'s content, so content downloaded from
    /// the fallback (`used_fallback`) records none. Best-effort: a failed
    /// write is logged.
    pub(super) async fn keep(&self, result: &StepResult, write: CacheWrite, used_fallback: bool) {
        let (Some(content_hash), Some(value)) = (&result.content_hash, &result.value) else {
            return;
        };
        let label = result.model.as_str();
        let own = result.from == ValueRef::Input;
        let Some(key) = self.key(label, own) else {
            return;
        };
        match write {
            CacheWrite::Nothing => return,
            CacheWrite::ValueAndHint => {
                if !self.store_value(label, &key, content_hash, value).await {
                    return;
                }
            }
            CacheWrite::HintOnly => {}
        }
        if let Some(url_hash) = self.url_hash.as_deref().filter(|_| own && !used_fallback)
            && let Err(error) = self
                .store
                .url_cache_store(
                    self.task_id, url_hash, label, &key, content_hash, self.fence,
                )
                .await
        {
            tracing::warn!(task = %self.task_id, model = %label, %error, "url cache store failed");
        }
    }

    /// Whether the write went through (a stale claim writes nothing).
    async fn store_value(&self, label: &str, key: &str, content_hash: &str, value: &Value) -> bool {
        match self
            .store
            .cache_store(self.task_id, content_hash, label, key, value, self.fence)
            .await
        {
            Ok(wrote) => wrote,
            Err(error) => {
                tracing::warn!(task = %self.task_id, model = %label, %error, "cache store failed");
                false
            }
        }
    }

    /// The URL fast path: the value of every step of `plan` that `part` has
    /// not finished, from the cache through the content the part's URL last
    /// resolved to, so the part needs no download. All or nothing: `None`
    /// when one doesn't resolve, the part has no such URL, or the plan has a
    /// `stop_if` (the fast path would take a step's value past its gate). A
    /// step that reads text an earlier step read off a still resolves by
    /// that text's hash; one that reads a video's text does not.
    pub(super) async fn by_url(&self, plan: &Plan, part: &PartRun<'_>) -> Option<Vec<UrlHit>> {
        let url_hash = self.url_hash.as_deref()?;
        if plan.steps().any(|step| step.stop_if.is_some()) {
            return None;
        }
        let mut values: BTreeMap<&StepName, Value> = BTreeMap::new();
        let mut hits = Vec::new();
        for step in plan.steps() {
            if part.is_finished(&step.name) {
                continue;
            }
            let label = step.model.as_str();
            let model = self.live.config.models.get(label)?;
            let hit = match &step.from {
                ValueRef::Input => {
                    let key = self.key(label, true)?;
                    let content_hash = match self
                        .store
                        .url_cache_lookup(url_hash, label, &key, self.fresh_after)
                        .await
                    {
                        Ok(found) => found?,
                        Err(error) => {
                            tracing::warn!(task = %self.task_id, model = %label, %error, "url cache lookup failed");
                            return None;
                        }
                    };
                    let value = self.lookup(label, true, &content_hash).await?;
                    UrlHit {
                        step: step.name.clone(),
                        value,
                        content_hash: Some(content_hash),
                    }
                }
                ValueRef::Output(source) => {
                    if self.video || model.architecture.output() == OutputKind::Text {
                        return None;
                    }
                    let read = values
                        .get(source)
                        .or_else(|| part.result(source).and_then(|r| r.value.as_ref()));
                    let Some(Value::Text(text)) = read else {
                        return None;
                    };
                    if text.text.trim().is_empty() {
                        UrlHit {
                            step: step.name.clone(),
                            value: Value::Classification(Classification::default()),
                            content_hash: None,
                        }
                    } else {
                        let content_hash = text.content_hash();
                        let value = self.lookup(label, false, &content_hash).await?;
                        UrlHit {
                            step: step.name.clone(),
                            value,
                            content_hash: Some(content_hash),
                        }
                    }
                }
                ValueRef::InputAudio => return None,
            };
            values.insert(&step.name, hit.value.clone());
            hits.push(hit);
        }
        Some(hits)
    }

    /// Whether `value` is what `model` gives on the part's own content
    /// (`own`) or on text: text from a model that reads text, a scan from a
    /// classifier over a video, a classification otherwise.
    fn fits(&self, model: &ModelConfig, own: bool, value: &Value) -> bool {
        match value {
            Value::Text(_) => model.architecture.output() == OutputKind::Text,
            Value::Scan(_) => model.architecture.output() != OutputKind::Text && own && self.video,
            Value::Classification(_) => {
                model.architecture.output() != OutputKind::Text && !(own && self.video)
            }
        }
    }
}
