//! Structural validation. Catches reference and shape problems before startup.
//!
//! The "exit if zero models" rule is a *start* policy, not a validity error
//! (a default `[app]`-only config is valid for the `config` command); see
//! [`Config::has_models`].

use super::Config;
use crate::error::ConfigError;
use crate::model::{HashSource, LabelMap, ModelConfig};
use crate::sections::Backend;
use crate::strategy::SamplingKind;
use crate::values::{Duration, DurationError};
use apollo_domain::place::ServerName;
use apollo_domain::{Architecture, MAX_WAIT_SECONDS, OutputKind};
use std::collections::BTreeMap;
use std::path::Path;

impl Config {
    /// `secret`, which a server is to run this config with; an error when a
    /// judge needs one and there is none. [`Config::validate`] doesn't ask
    /// for it: a policy can be checked without one.
    pub fn require_subject_secret<T>(&self, secret: Option<T>) -> Result<Option<T>, ConfigError> {
        match self.judges.keys().next() {
            Some(judge) if secret.is_none() => Err(ConfigError::NoSubjectSecret(judge.clone())),
            _ => Ok(secret),
        }
    }

    /// Collect all problems; `Ok` only if there are none.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut errs: Vec<String> = Vec::new();

        for (name, strat) in &self.strategies {
            strat.check_sampling(name, &mut errs);
        }
        for (name, strat) in &self.strategies {
            strat.check_limits(name, &mut errs);
        }
        let labels = self.check_models(&mut errs);
        self.check_shared_lists(&mut errs);
        let catalog = self.catalog_with(&labels, &mut errs);
        for (name, plan) in &self.plans {
            if let Err(e) = plan.compile(name, &catalog) {
                errs.push(e.to_string());
            }
        }

        if !self.judges.is_empty() {
            let facts = self.facts_with(&catalog);
            for (name, judge) in &self.judges {
                judge.validate(name, &facts, &mut errs);
            }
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

        for (scope, subjects) in self.auth.scopes.named() {
            if subjects.iter().any(String::is_empty) {
                errs.push(format!(
                    "auth.scopes.{scope}: a subject can't be empty (tokens always have one)"
                ));
            }
        }

        if !(1..=3600).contains(&self.database.lease_secs) {
            errs.push(format!(
                "database.lease_secs must be from 1 to 3600 (got {})",
                self.database.lease_secs
            ));
        }
        if let Some(node) = &self.app.node_id
            && let Err(e) = node.parse::<ServerName>()
        {
            errs.push(format!("app.node_id: {e}"));
        }
        if let Err(e) = Self::check_max_wait(&self.app.max_wait) {
            errs.push(e);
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

        if self.inference.cpu_threads == Some(0) {
            errs.push(
                "inference.cpu_threads must be at least 1; leave it out for the default count"
                    .into(),
            );
        }
        if self.app.max_concurrent == 0 {
            errs.push("app.max_concurrent must be at least 1".into());
        }
        let (total, bulk) = (self.app.max_concurrent, self.app.max_concurrent_bulk);
        if bulk == Some(0) {
            errs.push("app.max_concurrent_bulk must be at least 1".into());
        }
        if let Some(bulk) = bulk.filter(|bulk| *bulk > total) {
            errs.push(format!(
                "app.max_concurrent_bulk must be at most app.max_concurrent ({total}), got {bulk}"
            ));
        }
        let level = self.app.log_level.as_str();
        if !["trace", "debug", "info", "warn", "error"]
            .contains(&level.to_ascii_lowercase().as_str())
        {
            errs.push(format!(
                "app.log_level must be trace, debug, info, warn or error (got `{level}`)"
            ));
        }
        if let Some(secret) = self.webhook.as_ref().and_then(|w| w.secret.as_ref())
            && secret.expose().is_empty()
        {
            errs.push("webhook.secret must not be empty; leave it out to send unsigned".into());
        }

        for (key, value) in [
            ("app.max_memory", &self.app.max_memory),
            ("limits.max_download", &self.limits.max_download),
            ("limits.max_text", &self.limits.max_text),
            ("limits.max_request_bytes", &self.limits.max_request_bytes),
        ] {
            if let Err(e) = crate::values::parse_size(value) {
                errs.push(format!("{key}: {e}; `0` means no limit"));
            }
        }
        self.limits
            .check_subject_limits(!self.judges.is_empty(), &mut errs);

        if let Some(retention) = &self.database.retention
            && let Err(e) = Self::check_retention(retention)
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
            Backend::Postgres => {
                errs.push("database.backend = 'postgres' is not supported yet".into());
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
    /// Returns the labels each model configures in `id2label`, `labels_file`
    /// or its `path` folder's `config.json`, for the plan checks.
    pub(super) fn check_models(&self, errs: &mut Vec<String>) -> BTreeMap<String, LabelMap> {
        let mut labels = BTreeMap::new();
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
            if let Some(map) = model.validate(label, errs) {
                labels.insert(label.clone(), map);
            }
        }
        labels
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

    /// `[database].retention` must be a duration the engine can take from the
    /// current time in i64 seconds.
    fn check_retention(text: &str) -> Result<(), String> {
        match text.parse::<Duration>() {
            Ok(window) if i64::try_from(window.as_secs()).is_ok() => Ok(()),
            Ok(_) | Err(DurationError::TooLarge(_)) => Err(format!(
                "`{text}` is too large; the most is {} seconds",
                i64::MAX
            )),
            Err(e) => Err(e.to_string()),
        }
    }

    /// `[app].max_wait` must be at least a minute, and short enough for a
    /// database to store the time it ends at.
    fn check_max_wait(text: &str) -> Result<(), String> {
        const CENTURY: u64 = 36_500 * 86_400;
        let too_long = || format!("`app.max_wait` must be at most 36500d (got `{text}`)");
        match text.parse::<Duration>() {
            Ok(wait) if wait.as_secs() < 60 => {
                Err(format!("`app.max_wait` must be at least 1m (got `{text}`)"))
            }
            Ok(wait) if wait.as_secs() <= CENTURY => Ok(()),
            Ok(_) | Err(DurationError::TooLarge(_)) => Err(too_long()),
            Err(e) => Err(format!("`app.max_wait`: {e}")),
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
