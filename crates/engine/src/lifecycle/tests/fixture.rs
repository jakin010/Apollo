//! The handle on a scratch database over the tiny models, and Classify
//! submissions to it.

use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_config::Config;
use apollo_domain::MediaKind;
use apollo_domain::plan::PlanChoice;
use apollo_domain::task::{RunProfile, WorkClass};

use crate::lifecycle::Engine;
use crate::submit::{ClassifySubmission, Content};
use crate::testing::config::config_in;
use crate::testing::fixture::Fixture;
use crate::testing::live::{TinyFolders, TinyLive};
use crate::testing::ppm;
use crate::testing::recorder::Recorder;
use crate::testing::store::Scratch;

/// The tiny models' folders, and configs naming them and a database.
pub(super) struct Tiny {
    folders: TinyFolders,
}

impl Tiny {
    pub(super) fn new() -> Self {
        let (_, folders) = TinyLive::new("").into_shared();
        Self { folders }
    }

    /// `toml` over the tiny models, on `scratch`'s database, its cache
    /// directory the folders'.
    pub(super) fn config(&self, scratch: &Scratch, toml: &str) -> Config {
        let mut config = config_in(self.folders.dir(), self.folders.models(), toml);
        config.database = scratch.database();
        config
    }

    /// The handle over `toml`, its webhooks going to the returned recorder.
    pub(super) async fn engine(&self, scratch: &Scratch, toml: &str) -> (Engine, Arc<Recorder>) {
        let sink = Arc::new(Recorder::default());
        let engine = Fixture::engine(self.config(scratch, toml), Some(sink.clone()))
            .await
            .unwrap();
        (engine, sink)
    }
}

/// Classify of a tiny image under the plan `plan`, with `metadata`, as a
/// unary request's `data`; the task's id.
pub(super) async fn classify(engine: &Engine, plan: &str, metadata: &[(&str, &str)]) -> String {
    let upload = engine
        .uploads()
        .stage(MediaKind::Image, ppm(8, 8, 1))
        .await
        .unwrap();
    let submission = ClassifySubmission {
        plan: PlanChoice::Named(plan.into()),
        content: Content::Data(upload),
        profile: RunProfile::Normal,
        class: WorkClass::Interactive,
        request_id: None,
        metadata: metadata
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<BTreeMap<_, _>>(),
        expected_blake3: None,
        expected_size: None,
    };
    engine.classify(submission, None).await.unwrap().id
}
