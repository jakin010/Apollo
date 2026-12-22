use std::collections::BTreeMap;
use std::fmt;

use apollo_config::{Config, ConfigError, PlanError};
use apollo_domain::Plan;
use apollo_domain::model::ModelName;
use apollo_policy::{PolicyError, PolicyFile, PolicyWarning};

/// What checking a policy file against a config found.
#[derive(Debug, Default)]
pub(super) struct PolicyReport {
    file: String,
    errors: Vec<PolicyError>,
    /// Only looked for in a policy without errors.
    warnings: Vec<PolicyWarning>,
    /// The set id and label id of each label without evidence.
    needs_model: Vec<(String, String)>,
    unchecked: Vec<Unchecked>,
    /// The required models whose video scan acts on their trigger.
    stale_on_trigger: Vec<ModelName>,
}

/// Something a check had to leave out.
#[derive(Debug)]
enum Unchecked {
    /// The labels of a model, which the config doesn't tell.
    Labels(ModelName),
    /// A configured plan that doesn't compile.
    Plan(PlanError),
    /// Every configured plan, because of a problem with the models.
    Plans(ConfigError),
}

impl PolicyReport {
    /// Checks `text`, the content of `file`, as the policy of a rule judge.
    pub(super) fn new(file: String, text: &str, config: &Config) -> Self {
        let policy = match text.parse::<PolicyFile>() {
            Ok(policy) => policy,
            Err(error) => {
                return Self {
                    errors: vec![error.in_file(&file)],
                    file,
                    ..Self::default()
                };
            }
        };
        let facts = config.model_facts();
        let (plans, unchecked_plans) = Self::compile_plans(config);
        let mut unlabelled = policy.models_to_check(&plans);
        unlabelled.retain(|model| {
            facts
                .get(model)
                .is_some_and(|facts| facts.enabled && facts.labels.is_pending())
        });

        let errors = policy.compile(&facts, None).err().unwrap_or_default();
        let warnings = if errors.is_empty() {
            policy.warnings(&facts, &plans, None)
        } else {
            Vec::new()
        };
        Self {
            errors: errors
                .into_iter()
                .map(|error| error.in_file(&file))
                .collect(),
            warnings,
            needs_model: policy
                .labels_without_evidence()
                .into_iter()
                .map(|(set, label)| (set.to_string(), label.to_string()))
                .collect(),
            unchecked: unlabelled
                .into_iter()
                .map(|model| Unchecked::Labels(model.clone()))
                .chain(unchecked_plans)
                .collect(),
            stale_on_trigger: policy
                .models_stale_on_trigger(&facts)
                .into_iter()
                .cloned()
                .collect(),
            file,
        }
    }

    /// The configured plans that compile, by name, and what is left out.
    fn compile_plans(config: &Config) -> (BTreeMap<String, Plan>, Vec<Unchecked>) {
        let mut plans = BTreeMap::new();
        if config.plans.is_empty() {
            return (plans, Vec::new());
        }
        let catalog = match config.model_catalog() {
            Ok(catalog) => catalog,
            Err(error) => return (plans, vec![Unchecked::Plans(error)]),
        };
        let mut unchecked = Vec::new();
        for (name, plan) in &config.plans {
            match plan.compile(name, &catalog) {
                Ok(compiled) => {
                    plans.insert(name.clone(), compiled.plan);
                }
                Err(error) => unchecked.push(Unchecked::Plan(error)),
            }
        }
        (plans, unchecked)
    }

    /// Fails when the policy has errors.
    pub(super) fn outcome(&self) -> Result<(), ConfigError> {
        if self.errors.is_empty() {
            return Ok(());
        }
        let errors = Self::count(self.errors.len(), "error");
        Err(ConfigError::Policy(format!(
            "policy `{}` has {errors}",
            self.file
        )))
    }

    fn count(count: usize, noun: &str) -> String {
        let plural = if count == 1 { "" } else { "s" };
        format!("{count} {noun}{plural}")
    }

    /// `title` and a line for each item; nothing without items.
    fn write_part<T: fmt::Display>(
        f: &mut fmt::Formatter<'_>, title: &str, items: impl IntoIterator<Item = T>,
    ) -> fmt::Result {
        let mut items = items.into_iter().peekable();
        if items.peek().is_some() {
            writeln!(f, "{title}:")?;
        }
        items.try_for_each(|item| writeln!(f, "  {item}"))
    }
}

impl fmt::Display for PolicyReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let file = &self.file;
        Self::write_part(f, "errors", &self.errors)?;
        Self::write_part(
            f,
            "warnings",
            self.warnings
                .iter()
                .map(|warning| format!("{file}: {warning}")),
        )?;
        Self::write_part(
            f,
            "labels without evidence, on which a judge without a language model abstains",
            self.needs_model
                .iter()
                .map(|(set, label)| format!("`{label}` in set `{set}`")),
        )?;
        Self::write_part(f, "not checked", &self.unchecked)?;
        Self::write_part(
            f,
            "notes",
            self.stale_on_trigger.iter().map(|model| {
                format!(
                    "the video scan of model `{model}` acts on its `trigger`: changing that \
                     trigger makes every earlier result of the model stale, those of images too"
                )
            }),
        )?;

        if !self.errors.is_empty() {
            let errors = Self::count(self.errors.len(), "error");
            writeln!(
                f,
                "{file}: {errors}; warnings are looked for once there are none"
            )
        } else if !self.warnings.is_empty() {
            let warnings = Self::count(self.warnings.len(), "warning");
            writeln!(f, "{file}: no errors, {warnings}")
        } else if !self.unchecked.is_empty() {
            writeln!(
                f,
                "{file}: the policy is fine, except for what was not checked"
            )
        } else {
            writeln!(f, "{file}: the policy is fine")
        }
    }
}

impl fmt::Display for Unchecked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Labels(model) => write!(
                f,
                "the labels of model `{model}`, which the config doesn't give or which can't be \
                 read"
            ),
            Self::Plan(error) => write!(f, "{error}"),
            Self::Plans(ConfigError::Validation(problems)) => {
                write!(f, "the configured plans: {}", problems.join("; "))
            }
            Self::Plans(error) => write!(f, "the configured plans: {error}"),
        }
    }
}
