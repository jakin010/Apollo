use std::collections::BTreeMap;

use apollo_policy::Policy;
use serde_json::json;

use crate::live::Live;

/// A hash over the settings that mains on one database should share: the
/// enabled models with their revision and thresholds, the plans, and the judges
/// with their policy's revision. Two mains with the same one give the same
/// results. It is written where every main reads it, so no path and no secret
/// goes in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SettingsHash(String);

impl SettingsHash {
    pub(super) fn of(live: &Live) -> Self {
        let models = live.config.models.iter();
        let models: BTreeMap<_, _> = models
            .filter(|(_, model)| model.enabled)
            .map(|(label, model)| {
                let settings = json!({
                    "mr1": live.workers.mr1(label).as_deref(),
                    "trigger": model.trigger,
                    "scan": model.scan,
                    "score_threshold": model.score_threshold,
                });
                (label, settings)
            })
            .collect();
        let judges = live.judges.all();
        let judges: BTreeMap<_, _> = judges
            .iter()
            .map(|(name, judge)| (name.as_str(), judge.policy().map(Policy::revision)))
            .collect();
        let settings = json!({
            "models": models,
            "plans": live.catalog.plans(),
            "judges": judges,
        });
        let hash = blake3::hash(settings.to_string().as_bytes());
        Self(hash.to_hex().to_string())
    }

    pub(super) fn into_string(self) -> String {
        self.0
    }
}
