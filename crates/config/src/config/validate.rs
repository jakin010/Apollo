//! Structural validation. Catches reference and shape problems before startup.
//!
//! The "exit if zero models" rule is a *start* policy, not a validity error
//! (a default `[app]`-only config is valid for the `config` command); see
//! [`Config::has_models`].

use super::Config;
use crate::database::Backend;
use crate::error::ConfigError;
use crate::model::{HashSource, ModelConfig};
use crate::strategy::SamplingKind;
use apollo_domain::{Architecture, MAX_WAIT_SECONDS, NodeId, OutputKind};
use std::path::Path;

impl Config {
    /// Collect all problems; `Ok` only if there are none.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut errs: Vec<String> = Vec::new();

        for (name, strat) in &self.strategies {
            strat.check_sampling(name, &mut errs);
        }
        for (name, strat) in &self.strategies {
            strat.check_limits(name, &mut errs);
        }
        self.check_models(&mut errs);
        self.check_shared_lists(&mut errs);
        for (name, pipeline) in &self.pipelines {
            pipeline.validate(name, &self.models, &mut errs);
        }

        if let Some(tls) = &self.tls {
            let files = [
                ("cert_file", Some(&tls.cert_file)),
                ("key_file", Some(&tls.key_file)),
                ("client_ca_file", tls.client_ca_file.as_ref()),
            ];
            for (field, path) in files {
                if let Some(path) = path
                    && !Path::new(path).is_file()
                {
                    errs.push(format!("tls.{field} `{path}` does not exist"));
                }
            }
        }

        if self
            .auth
            .blocklist_subjects
            .iter()
            .any(std::string::String::is_empty)
        {
            errs.push(
                "auth.blocklist_subjects: a subject can't be empty (tokens always have one)".into(),
            );
        }

        if !(1..=3600).contains(&self.database.lease_secs) {
            errs.push(format!(
                "database.lease_secs must be from 1 to 3600 (got {})",
                self.database.lease_secs
            ));
        }
        if let Some(node) = &self.app.node_id
            && let Err(e) = node.parse::<NodeId>()
        {
            errs.push(format!("app.node_id `{node}`: {e}"));
        }
        if !(1..=3600).contains(&self.blocklist.poll_secs) {
            errs.push(format!(
                "blocklist.poll_secs must be from 1 to 3600 (got {})",
                self.blocklist.poll_secs
            ));
        }
        if self.blocklist.max_entries == 0 {
            errs.push("blocklist.max_entries must be at least 1".into());
        }

        if let Err(list) = self.metrics.allowlist() {
            errs.extend(list.into_iter().map(|e| format!("metrics.allow {e}")));
        }
        if let Err(list) = self.health.allowlist() {
            errs.extend(list.into_iter().map(|e| format!("health.allow {e}")));
        }
        self.check_listeners(&mut errs);
        let at = self.health.degraded_at;
        if !(at > 0.0 && at <= 1.0) {
            errs.push(format!(
                "health.degraded_at must be above 0 and at most 1 (got {at})"
            ));
        }
        for (field, secs) in [
            ("app.drain_delay_secs", self.app.drain_delay_secs),
            ("app.drain_timeout_secs", self.app.drain_timeout_secs),
        ] {
            if secs > 3600 {
                errs.push(format!("{field} must be at most 3600 (got {secs})"));
            }
        }
        let grace = self.app.max_connection_age_grace_secs;
        if grace < MAX_WAIT_SECONDS {
            errs.push(format!(
                "app.max_connection_age_grace_secs must be at least {MAX_WAIT_SECONDS}, \
                 the longest wait_seconds (got {grace})"
            ));
        }

        for (key, value) in [
            ("app.max_memory", &self.app.max_memory),
            ("limits.max_download", &self.limits.max_download),
            ("limits.max_text", &self.limits.max_text),
        ] {
            if let Err(e) = crate::units::parse_size(value) {
                errs.push(format!("{key}: {e}"));
            }
        }

        if let Some(retention) = &self.database.retention
            && let Err(e) = retention_secs(retention)
        {
            errs.push(format!("database.retention: {e}"));
        }
        if let Some(ttl) = self.cache.as_ref().and_then(|c| c.ttl_secs)
            && i64::try_from(ttl).is_err()
        {
            errs.push(format!(
                "cache.ttl_secs must be at most {} (got {ttl})",
                i64::MAX
            ));
        }

        match self.database.backend {
            Backend::Postgres if self.database.postgres.is_none() => {
                errs.push(
                    "database.backend = 'postgres' but [database.postgres] is missing".into(),
                );
            }
            Backend::Surrealdb if self.database.surrealdb.is_none() => errs
                .push("database.backend = 'surrealdb' but [database.surrealdb] is missing".into()),
            _ => {}
        }

        if errs.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Validation(errs))
        }
    }

    /// Each model: how it fits the strategy it names, then its own checks.
    fn check_models(&self, errs: &mut Vec<String>) {
        for (label, model) in &self.models {
            if let Some(vs) = &model.video_strategy
                && !self.strategies.contains_key(vs)
            {
                errs.push(format!(
                    "model '{label}': video_strategy '{vs}' is not defined"
                ));
            }
            // A refine step looks closer at frames scoring just below the
            // model's trigger, so it needs the model to define one. A model
            // that reads text has no scores: confirm and refine do nothing
            // for it, and it may share a strategy that uses them.
            if let Some(strat) = model
                .video_strategy
                .as_ref()
                .and_then(|vs| self.strategies.get(vs))
                .filter(|_| model.architecture.output() != OutputKind::Text)
            {
                if strat.confirm > 0 && model.trigger.is_none() {
                    errs.push(format!(
                        "model '{label}': its strategy sets confirm, which needs the model's [models.{label}.trigger] labels and threshold"
                    ));
                }
                for s in strat
                    .sampling
                    .iter()
                    .filter(|s| s.method == SamplingKind::Refine)
                {
                    match &model.trigger {
                        None => errs.push(format!(
                            "model '{label}': strategy step {} is 'refine', which needs the model's [models.{label}.trigger] labels and threshold",
                            s.step
                        )),
                        Some(t) => {
                            if let Some(m) = s.min_score
                                && m >= t.threshold
                            {
                                errs.push(format!(
                                    "model '{label}': refine min_score ({m}) must be below the trigger threshold ({})",
                                    t.threshold
                                ));
                            }
                        }
                    }
                }
            }
            model.validate(label, errs);
        }
    }

    /// Models naming one database `list` share it, so they must agree on
    /// what its category ids mean.
    fn check_shared_lists(&self, errs: &mut Vec<String>) {
        let mut first: std::collections::BTreeMap<&str, (&str, &ModelConfig)> =
            std::collections::BTreeMap::new();
        for (label, model) in &self.models {
            if model.architecture != Architecture::Pdq
                || model.hash_source != Some(HashSource::Database)
            {
                continue;
            }
            let Some(list) = model.list.as_deref() else {
                continue;
            };
            match first.get(list) {
                None => {
                    first.insert(list, (label, model));
                }
                Some((other, o)) if o.categories != model.categories => errs.push(format!(
                    "model '{label}': it shares list '{list}' with model '{other}', so its `categories` must be the same"
                )),
                Some(_) => {}
            }
        }
    }

    /// Number of models defined.
    pub fn model_count(&self) -> usize {
        self.models.len()
    }

    /// Whether any model is defined. The daemon exits at startup if this is false.
    pub fn has_models(&self) -> bool {
        !self.models.is_empty()
    }
}

/// `[database].retention` in seconds, with the grammar of
/// `apollo_storage::retention::parse` (a whole number and one unit of s, m,
/// h, d or w), bounded so the engine's `now - retention` fits in i64.
fn retention_secs(text: &str) -> Result<i64, String> {
    let not_a_duration = || {
        format!(
            "`{text}` is not a duration; use a whole number with a unit s, m, h, d or w (e.g. `30d`)"
        )
    };
    let too_large = || format!("`{text}` is too large; the most is {} seconds", i64::MAX);
    let trimmed = text.trim();
    let split = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(not_a_duration)?;
    let (number, unit) = trimmed.split_at(split);
    let unit_secs: u64 = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => return Err(not_a_duration()),
    };
    if number.is_empty() {
        return Err(not_a_duration());
    }
    // Only digits are left, so a failed parse is an overflow.
    let count: u64 = number.parse().map_err(|_| too_large())?;
    count
        .checked_mul(unit_secs)
        .and_then(|secs| i64::try_from(secs).ok())
        .ok_or_else(too_large)
}
