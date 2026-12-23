use apollo_domain::MediaKind;
use apollo_domain::model::ModelName;

use super::KeyPath;

/// One thing in a policy that is allowed but likely wrong, and where.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{key}: {problem}")]
pub struct PolicyWarning {
    /// The full path of the key, such as `sets[0].labels[1].definition`.
    pub key: String,
    pub problem: WarningProblem,
}

impl PolicyWarning {
    /// The key's place in the usual order of a policy, to sort by.
    pub(super) fn place(&self) -> Vec<usize> {
        KeyPath(&self.key).place()
    }
}

/// What is likely wrong.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum WarningProblem {
    /// A configured plan stops before a model whose result the policy requires.
    #[error(
        "plan `{plan}` can stop before `{hidden}` runs, on `{model}`/`{label}` at {threshold}, \
         which triggers nothing in the policy"
    )]
    PlanStop {
        plan: String,
        hidden: ModelName,
        model: ModelName,
        label: String,
        threshold: f32,
    },
    /// A configured plan gives a result that the policy reads but, for this kind
    /// of media, leaves out.
    #[error(
        "plan `{plan}` also gives `{model}`{}, which counts {} in {} as it isn't named here",
        from.as_ref().map(|from| format!(" from `{from}`")).unwrap_or_default(),
        if *is_gate { "only when it stops a required result" } else { "for nothing" },
        if *kind == MediaKind::Video { "a video" } else { "an image" }
    )]
    NotRequired {
        plan: String,
        model: ModelName,
        /// The model whose text `model` read.
        from: Option<ModelName>,
        /// An image or a video.
        kind: MediaKind,
        /// Whether the plan can stop on it before a required result.
        is_gate: bool,
    },
    #[error(
        "the later stages are skipped on `{model}`/`{label}` at {threshold}, which triggers \
         nothing in the policy"
    )]
    ScreenStop {
        model: ModelName,
        label: String,
        threshold: f32,
    },
    #[error(
        "a video scan stops early on `{model}`/`{label}` at {threshold}, which triggers nothing \
         in the policy"
    )]
    ScanStop {
        model: ModelName,
        label: String,
        threshold: f32,
    },
    #[error(
        "review_from {review_from} is below {kept}, the lowest score `{model}` keeps for `{label}`"
    )]
    ReviewBelowKept {
        review_from: f32,
        kept: f32,
        model: ModelName,
        label: String,
    },
    #[error(
        "model `{model}` keeps its top {max_kept} labels, which can leave out `{}`",
        labels.join("`, `")
    )]
    CutByCount {
        model: ModelName,
        max_kept: usize,
        labels: Vec<String>,
    },
    #[error("no screen and no `require` runs model `{0}`")]
    NeverRun(ModelName),
    #[error("missing, so the text of fields and parts is not screened")]
    NoTextScreens,
    #[error("missing, and the label has no `evidence`")]
    NoDefinition,
    #[error("model `{0}` has no pinned `revision`")]
    NotPinned(ModelName),
    #[error("label id `{label}` names {group}")]
    SensitiveLabelId { label: String, group: &'static str },
    #[error("set id `{set}` names {group}")]
    SensitiveSetId { set: String, group: &'static str },
    #[error("`{word}` names {group}")]
    SensitiveDefinition { word: String, group: &'static str },
}
