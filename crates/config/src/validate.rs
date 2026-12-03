//! Structural validation. Catches reference and shape problems before startup.
//!
//! The "exit if zero models" rule is a *start* policy, not a validity error
//! (a default `[app]`-only config is valid for the `config` command); see
//! [`Config::has_models`].

use crate::error::ConfigError;
use crate::schema::{
    Backend, Config, HashSource, ModelConfig, PipelineConfig, PipelineStep, SamplingKind,
};
use apollo_domain::{Architecture, MAX_WAIT_SECONDS, ModelInput, OutputKind};
use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::Path;

/// Most frames `confirm` may ask for: twice this many are sampled around a
/// candidate, and their frame indices are derived from its index.
pub const MAX_CONFIRM: u32 = 8;

impl Config {
    /// Collect all problems; `Ok` only if there are none.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut errs: Vec<String> = Vec::new();

        for (name, strat) in &self.strategies {
            if strat.sampling.is_empty() {
                errs.push(format!(
                    "strategy '{name}': must define at least one sampling step"
                ));
            }
            let mut seen = BTreeSet::new();
            for s in &strat.sampling {
                if !seen.insert(s.step) {
                    errs.push(format!("strategy '{name}': duplicate step {}", s.step));
                }
                let required: Vec<(&str, bool)> = match s.method {
                    SamplingKind::Fps => vec![("fps", s.fps.is_some())],
                    SamplingKind::Uniform => vec![("count", s.count.is_some())],
                    SamplingKind::EveryNth => vec![("nth", s.nth.is_some())],
                    SamplingKind::Scene => vec![("threshold", s.threshold.is_some())],
                    SamplingKind::Refine => vec![
                        ("min_score", s.min_score.is_some()),
                        ("window", s.window.is_some()),
                        ("fps", s.fps.is_some()),
                    ],
                    SamplingKind::Iframes => vec![],
                };
                for (param, _) in required.iter().filter(|(_, present)| !present) {
                    errs.push(format!(
                        "strategy '{name}' step {}: method '{:?}' requires '{param}'",
                        s.step, s.method
                    ));
                }
                if s.random && s.method != SamplingKind::Uniform {
                    errs.push(format!(
                        "strategy '{name}' step {}: 'random' only applies to method 'uniform'",
                        s.step
                    ));
                }
                if s.min_gap.is_some() && s.method != SamplingKind::Scene {
                    errs.push(format!(
                        "strategy '{name}' step {}: 'min_gap' only applies to method 'scene'",
                        s.step
                    ));
                }
                if let Some(g) = s.min_gap
                    && (!g.is_finite() || g < 0.0)
                {
                    errs.push(format!(
                        "strategy '{name}' step {}: min_gap must be a finite number of seconds >= 0 (got {g})",
                        s.step
                    ));
                }
                if s.method == SamplingKind::Refine {
                    if let Some(m) = s.min_score
                        && (!m.is_finite() || !(0.0..1.0).contains(&m))
                    {
                        errs.push(format!(
                            "strategy '{name}' step {}: min_score must be within 0.0..1.0 (got {m})",
                            s.step
                        ));
                    }
                    if let Some(w) = s.window
                        && (!w.is_finite() || w <= 0.0 || w > 60.0)
                    {
                        errs.push(format!(
                            "strategy '{name}' step {}: window must be > 0 and at most 60 seconds (got {w})",
                            s.step
                        ));
                    }
                    if let Some(f) = s.fps
                        && (!f.is_finite() || f <= 0.0 || f > 60.0)
                    {
                        errs.push(format!(
                            "strategy '{name}' step {}: fps must be > 0 and at most 60 (got {f})",
                            s.step
                        ));
                    }
                }
                if let SamplingKind::Scene = s.method
                    && let Some(t) = s.threshold
                    && (!t.is_finite() || !(0.0..=1.0).contains(&t))
                {
                    errs.push(format!(
                                "strategy '{name}' step {}: scene threshold must be finite and within 0.0..=1.0 (got {t})",
                                s.step
                            ));
                }
            }
        }

        for (name, strat) in &self.strategies {
            if strat.max_frames == Some(0) {
                errs.push(format!(
                    "strategy '{name}': max_frames must be at least 1 (omit it for no limit)"
                ));
            }
            if strat.confirm > MAX_CONFIRM {
                errs.push(format!(
                    "strategy '{name}': confirm must be at most {MAX_CONFIRM} (got {})",
                    strat.confirm
                ));
            }
            let w = strat.confirm_window;
            if strat.confirm > 0 && (!w.is_finite() || w <= 0.05 || w > 5.0) {
                errs.push(format!(
                    "strategy '{name}': confirm_window must be above 0.05 and at most 5 seconds (got {w})"
                ));
            }
            let last_planned = strat
                .sampling
                .iter()
                .filter(|s| s.method != SamplingKind::Refine)
                .map(|s| s.step)
                .max();
            for s in strat
                .sampling
                .iter()
                .filter(|s| s.method == SamplingKind::Refine)
            {
                if last_planned.is_some_and(|last| s.step < last) {
                    errs.push(format!(
                        "strategy '{name}' step {}: a 'refine' step looks at the scores of the other steps, so it must come after all of them",
                        s.step
                    ));
                }
            }
        }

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
            // Any model that gives scores may have a trigger: its results say
            // whether it fired. (A model that reads text has none: refused in
            // `validate_architecture`.)
            if model.trigger.as_ref().is_some_and(|t| t.labels.is_empty()) {
                errs.push(format!(
                    "model '{label}': trigger must list at least one label"
                ));
            }
            if !model.labels.is_empty() && model.taxonomy_file.is_some() {
                errs.push(format!(
                    "model '{label}': set either `labels` or `taxonomy_file`, not both"
                ));
            }
            if let Some(tf) = &model.taxonomy_file
                && !Path::new(tf).exists()
            {
                errs.push(format!(
                    "model '{label}': taxonomy file `{}` does not exist",
                    tf
                ));
            }
            validate_architecture(label, model, &mut errs);
        }
        self.check_shared_lists(&mut errs);

        for (name, pipeline) in &self.pipelines {
            if pipeline.steps.is_empty() {
                errs.push(format!("pipeline '{name}': has no steps"));
            }
            let mut orders = BTreeSet::new();
            let mut seen = BTreeSet::new();
            for step in &pipeline.steps {
                let models = step.models();
                if models.is_empty() {
                    errs.push(format!(
                        "pipeline '{name}': step {} lists no models",
                        step.order
                    ));
                }
                for model in models {
                    if !self.models.contains_key(model) {
                        errs.push(format!(
                            "pipeline '{name}': step references unknown model '{model}'"
                        ));
                    }
                    if !seen.insert(model.as_str()) {
                        errs.push(format!(
                            "pipeline '{name}': model '{model}' appears in more than one step"
                        ));
                    }
                }
                if !orders.insert(step.order) {
                    errs.push(format!(
                        "pipeline '{name}': duplicate step order {}",
                        step.order
                    ));
                }
                if let Some(source) = &step.input {
                    self.check_step_input(name, pipeline, step, source, &mut errs);
                }
                if let Some(gate) = step.gate_model()
                    && self
                        .models
                        .get(gate)
                        .is_some_and(|m| m.architecture.output() == OutputKind::Text)
                {
                    errs.push(format!(
                        "pipeline '{name}': step {} stop_if checks '{gate}', which reads text and has no labels; gate on a step that classifies its text",
                        step.order
                    ));
                }
                if let Some(stop) = &step.stop_if {
                    if stop.labels.is_empty() {
                        errs.push(format!(
                            "pipeline '{name}': step {} stop_if needs at least one label id",
                            step.order
                        ));
                    }
                    match &stop.model {
                        Some(m) if !models.contains(m) => errs.push(format!(
                            "pipeline '{name}': step {} stop_if.model '{m}' is not one of the step's models",
                            step.order
                        )),
                        None if models.len() > 1 => errs.push(format!(
                            "pipeline '{name}': step {} runs several models, so stop_if.model must name the one to check",
                            step.order
                        )),
                        _ => {}
                    }
                }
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
            && !is_name(node)
        {
            errs.push(format!(
                "app.node_id `{node}`: use 1 to 64 letters, digits, `.`, `_` or `-`"
            ));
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

    /// The listeners that run, each as its port's field, its host as
    /// written and its port: the gRPC port, then the health port and the
    /// agent port, then the metrics port.
    pub fn listeners(&self) -> Vec<(&'static str, &str, u16)> {
        let mut listeners = vec![("app.port", self.app.endpoint.as_str(), self.app.port)];
        if self.health.enabled {
            let host = self.health.bind_host(&self.app);
            listeners.push(("health.port", host, self.health.port));
            // 0 is off.
            if self.health.agent_port != 0 {
                listeners.push(("health.agent_port", host, self.health.agent_port));
            }
        }
        if self.metrics.enabled {
            let host = self.metrics.endpoint.as_str();
            listeners.push(("metrics.port", host, self.metrics.port));
        }
        listeners
    }

    /// The listeners that run: no port 0, and each its own port where their
    /// hosts, as written, overlap. A hostname that names another listener's
    /// IP is caught at start, once it resolves.
    fn check_listeners(&self, errs: &mut Vec<String>) {
        let listeners = self.listeners();
        for (i, &(field, host, port)) in listeners.iter().enumerate() {
            if port == 0 {
                errs.push(format!("{field} must not be 0"));
                continue;
            }
            for &(other, other_host, other_port) in &listeners[..i] {
                if port == other_port && hosts_overlap(host, other_host) {
                    errs.push(format!(
                        "{field} {port} is also {other}: give each listener its own port"
                    ));
                }
            }
        }
    }

    /// A step's `input`: a model of an earlier step that reads text, and
    /// only text models in the step to classify it.
    fn check_step_input(
        &self, name: &str, pipeline: &PipelineConfig, step: &PipelineStep, source: &str,
        errs: &mut Vec<String>,
    ) {
        let order = step.order;
        let earlier = pipeline
            .steps
            .iter()
            .any(|s| s.order < order && s.models().iter().any(|m| m == source));
        if !earlier {
            errs.push(format!(
                "pipeline '{name}': step {order} input '{source}' is not a model of an earlier step"
            ));
        } else if self
            .models
            .get(source)
            .is_some_and(|m| m.architecture.output() != OutputKind::Text)
        {
            errs.push(format!(
                "pipeline '{name}': step {order} input '{source}' does not read text (use a model like paddleocr_vl)"
            ));
        }
        for model in step.models() {
            if self
                .models
                .get(model)
                .is_some_and(|m| m.architecture.input() != ModelInput::Text)
            {
                errs.push(format!(
                    "pipeline '{name}': step {order} classifies the text '{source}' read, but '{model}' is not a text model"
                ));
            }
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

/// A name: 1 to 64 letters, digits, `.`, `_` or `-` (a node id, a blocklist).
fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Whether listeners bound to hosts `a` and `b` can clash on one port: the
/// same host, or a wildcard address that takes the other's connections too.
fn hosts_overlap(a: &str, b: &str) -> bool {
    match (a.parse::<IpAddr>(), b.parse::<IpAddr>()) {
        (Ok(a), Ok(b)) => addrs_overlap(a, b),
        (Ok(ip), Err(_)) | (Err(_), Ok(ip)) => ip.is_unspecified(),
        (Err(_), Err(_)) => a.eq_ignore_ascii_case(b),
    }
}

/// Whether listeners bound to `a` and `b` can clash on one port: the same
/// address, or a wildcard that takes the other's connections too (`::`
/// usually takes IPv4 too; `0.0.0.0` only IPv4).
pub fn addrs_overlap(a: IpAddr, b: IpAddr) -> bool {
    let covers =
        |wild: IpAddr, ip: IpAddr| wild.is_unspecified() && (wild.is_ipv6() || ip.is_ipv4());
    a == b || covers(a, b) || covers(b, a)
}

/// The fewest pixels PaddleOCR-VL reads an image at (its
/// `preprocessor_config.json` `min_pixels`); a smaller `max_pixels` could not
/// be met.
const MIN_READ_PIXELS: u64 = 147_384;

/// A SigLIP score threshold: from 0 to 1, with at most two decimals (scores
/// are calibrated so that hundredths are fine enough). Tolerates f32 rounding.
pub(crate) fn is_score_threshold(t: f64) -> bool {
    (0.0..=1.0).contains(&t) && (t * 100.0 - (t * 100.0).round()).abs() < 1e-4
}

/// The fields each architecture needs, and those it cannot use.
fn validate_architecture(label: &str, model: &ModelConfig, errs: &mut Vec<String>) {
    let arch = model.architecture.as_str();
    // Fields set where they have no meaning, collected apart from `errs` so
    // the arms below can add to it too.
    let mut misplaced = Vec::new();
    let mut not_for = |field: &str, set: bool, why: &str| {
        if set {
            misplaced.push(format!(
                "model '{label}': `{field}` {why} (architecture \"{arch}\")"
            ));
        }
    };
    let pdq_fields = [
        ("hash_list", model.hash_list.is_some()),
        ("categories", !model.categories.is_empty()),
        ("max_distance", model.max_distance.is_some()),
        ("min_quality", model.min_quality.is_some()),
        ("match_rotations", model.match_rotations.is_some()),
        ("hash_source", model.hash_source.is_some()),
        ("list", model.list.is_some()),
        ("emit_hashes", model.emit_hashes.is_some()),
    ];
    let siglip_fields = [
        ("labels", !model.labels.is_empty()),
        ("taxonomy_file", model.taxonomy_file.is_some()),
        ("prompt_template", model.prompt_template.is_some()),
        ("score_threshold", model.score_threshold.is_some()),
        ("max_results", model.max_results.is_some()),
    ];
    let is_text = model.architecture.input() == ModelInput::Text;
    let reads_text = model.architecture.output() == OutputKind::Text;
    if model.architecture != Architecture::Pdq {
        for (field, set) in pdq_fields {
            not_for(field, set, "only applies to architecture \"pdq\"");
        }
    }
    if !is_text {
        not_for(
            "multi_label",
            model.multi_label.is_some(),
            "only applies to text models",
        );
    }
    if !is_text && !reads_text {
        not_for(
            "max_tokens",
            model.max_tokens.is_some(),
            "only applies to text models and paddleocr_vl",
        );
    }
    if !reads_text {
        not_for(
            "max_pixels",
            model.max_pixels.is_some(),
            "only applies to paddleocr_vl (see [limits].max_pixels to refuse large images)",
        );
        not_for(
            "min_confidence",
            model.min_confidence.is_some(),
            "only applies to paddleocr_vl",
        );
    }
    match model.architecture {
        Architecture::Vit | Architecture::Siglip => {
            if model.repo.is_empty() {
                errs.push(format!("model '{label}': `repo` is required"));
            }
            if let Some(t) = model.score_threshold
                && !is_score_threshold(f64::from(t))
            {
                errs.push(format!(
                    "model '{label}': score_threshold must be from 0 to 1 with at most 2 decimals (got {t})"
                ));
            }
        }
        Architecture::Pdq => {
            if model.hash_source == Some(HashSource::Database) {
                match &model.list {
                    None => errs.push(format!(
                        "model '{label}': hash_source = \"database\" needs the `list` to match against"
                    )),
                    Some(list) if !is_name(list) => errs.push(format!(
                        "model '{label}': list `{list}`: use 1 to 64 letters, digits, `.`, `_` or `-`"
                    )),
                    Some(_) => {}
                }
                not_for(
                    "hash_list",
                    model.hash_list.is_some(),
                    "does not apply with hash_source = \"database\"",
                );
            } else {
                if model.list.is_some() {
                    errs.push(format!(
                        "model '{label}': `list` only applies with hash_source = \"database\""
                    ));
                }
                match &model.hash_list {
                    None => errs.push(format!("model '{label}': pdq models need a `hash_list`")),
                    Some(list) if !Path::new(list).is_file() => errs.push(format!(
                        "model '{label}': hash list `{list}` does not exist"
                    )),
                    Some(list) => {
                        if let Err(e) = check_hash_list(Path::new(list), &model.categories) {
                            errs.push(format!("model '{label}': hash list `{list}`: {e}"));
                        }
                    }
                }
            }
            if model.categories.is_empty() {
                errs.push(format!(
                    "model '{label}': pdq models need `categories`, e.g. categories = {{ 1 = \"known\" }}"
                ));
            }
            for id in model.categories.keys() {
                if id.parse::<u32>().is_err() {
                    errs.push(format!(
                        "model '{label}': category id '{id}' is not a number"
                    ));
                }
            }
            if model.max_distance.is_some_and(|d| d > 256) {
                errs.push(format!(
                    "model '{label}': max_distance is at most 256 (the hash's bits)"
                ));
            }
            if model.min_quality.is_some_and(|q| q > 100) {
                errs.push(format!("model '{label}': min_quality is at most 100"));
            }
            for (field, set) in siglip_fields {
                not_for(field, set, "does not apply");
            }
        }
        Architecture::Bert
        | Architecture::Distilbert
        | Architecture::XlmRoberta
        | Architecture::Modernbert
        | Architecture::DebertaV2 => {
            if model.repo.is_empty() {
                errs.push(format!("model '{label}': `repo` is required"));
            }
            if model.max_tokens.is_some_and(|t| t < 16) {
                errs.push(format!("model '{label}': max_tokens must be at least 16"));
            }
            for (field, set) in siglip_fields {
                not_for(field, set, "does not apply");
            }
            not_for(
                "video_strategy",
                model.video_strategy.is_some(),
                "does not apply to a text model",
            );
        }
        Architecture::PaddleocrVl => {
            if model.repo.is_empty() {
                errs.push(format!("model '{label}': `repo` is required"));
            }
            if model.max_tokens == Some(0) {
                errs.push(format!("model '{label}': max_tokens must be at least 1"));
            }
            if model
                .min_confidence
                .is_some_and(|c| !(0.0..=1.0).contains(&c))
            {
                errs.push(format!(
                    "model '{label}': min_confidence must be from 0 to 1"
                ));
            }
            if model.max_pixels.is_some_and(|p| p < MIN_READ_PIXELS) {
                errs.push(format!(
                    "model '{label}': max_pixels must be at least {MIN_READ_PIXELS} (the model's smallest input)"
                ));
            }
            for (field, set) in siglip_fields {
                not_for(field, set, "does not apply");
            }
            not_for(
                "trigger",
                model.trigger.is_some(),
                "needs labels; this model reads text (classify it with a pipeline step's `input`)",
            );
        }
    }
    errs.extend(misplaced);
}

/// Check a pdq hash list's lines: `<64 hex digits> <category id>`, the id one
/// of `categories`; blank lines and `#` comments allowed. Mirrors the parser
/// in `apollo-inference`, so a broken list is rejected before it is used.
fn check_hash_list(
    path: &Path, categories: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [hash, category] = fields[..] else {
            return Err(format!("line {}: expected `<hash> <category id>`", n + 1));
        };
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "line {}: '{hash}' is not a PDQ hash (64 hex digits)",
                n + 1
            ));
        }
        let known = category
            .parse::<u32>()
            .ok()
            .is_some_and(|id| categories.keys().any(|k| k.parse::<u32>() == Ok(id)));
        if !known {
            return Err(format!(
                "line {}: category '{category}' is not one of the model's `categories`",
                n + 1
            ));
        }
    }
    Ok(())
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
