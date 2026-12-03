//! Classifying text an earlier pipeline step read.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use apollo_config::TriggerConfig;
use apollo_domain::{Aggregation, Classification, ModelOutput, Sample, Scan, TextOutput};

use super::fetched::Fetched;
use super::model::with_timeout;
use crate::Engine;
use crate::error::EngineError;
use crate::ext::{Flagging, ScanExt};

impl Engine {
    /// Classify text an earlier pipeline step read (`input = "<model>"`): an
    /// image's text once, giving a classification (with no predictions when
    /// there is no text); a video's parts one by one, giving a scan of them —
    /// each label's highest score, and segments where the model's `trigger`
    /// labels reach its threshold. The video's frames without text count as
    /// clear samples for the segments (ending one, and bounding it), but are
    /// not listed. Parts go to the model a batch at a time, each
    /// classification bounded by the model's `timeout` from when its batch
    /// is sent, and a cancel stops between batches.
    pub(super) async fn run_on_text(
        &self, label: &str, fetched: &Fetched, text: &TextOutput, cancel: &AtomicBool,
    ) -> Result<ModelOutput, EngineError> {
        let timeout = self.model_timeout(label);
        let on_timeout = format!("model '{label}' timed out classifying text");
        if let Fetched::Video { info, .. } = fetched {
            let model = self.model_cfg(label)?;
            let batch = model.max_concurrent.max(1) as usize;
            let mut samples = Vec::with_capacity(text.parts.len() + text.blank.len());
            if !text.parts.is_empty() {
                let (handle, ..) = self.loaded(label).await?;
                for (n, chunk) in text.parts.chunks(batch).enumerate() {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(EngineError::Cancelled);
                    }
                    let calls = chunk.iter().map(|part| {
                        with_timeout(
                            timeout,
                            handle.classify_text(Arc::from(part.text.as_str())),
                            &on_timeout,
                        )
                    });
                    let results = futures::future::join_all(calls).await;
                    for (i, (part, classification)) in chunk.iter().zip(results).enumerate() {
                        samples.push(Sample {
                            index: (n * batch + i) as u32,
                            start: part.start,
                            end: part.end,
                            classification: classification?,
                        });
                    }
                }
            }
            let parts = samples.len() as u32;
            for (i, &at) in text.blank.iter().enumerate() {
                samples.push(Sample::frame(
                    parts + i as u32,
                    at,
                    Classification::default(),
                ));
            }
            let flagging = model
                .trigger
                .as_ref()
                .map(|TriggerConfig { labels, threshold }| Flagging {
                    labels,
                    threshold: *threshold,
                    rule: None,
                });
            let mut scan = Scan::assemble(samples, Aggregation::Max, flagging, info.duration);
            scan.samples.retain(|s| s.index < parts);
            return Ok(ModelOutput::Scan(scan));
        }
        if text.text.trim().is_empty() {
            return Ok(ModelOutput::Classification(Classification::default()));
        }
        let (handle, ..) = self.loaded(label).await?;
        let c = with_timeout(
            timeout,
            handle.classify_text(Arc::from(text.text.as_str())),
            &on_timeout,
        )
        .await?;
        Ok(ModelOutput::Classification(c))
    }
}
