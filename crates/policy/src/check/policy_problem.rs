use apollo_domain::ParseNameError;
use apollo_domain::model::ModelName;

/// What is wrong in a policy.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum PolicyProblem {
    #[error("line {line}: {message}")]
    NotToml { line: usize, message: String },
    #[error("key `{0}` is unknown")]
    UnknownKey(String),
    /// A missing key, or a value of the wrong type or form, in the parser's
    /// words.
    #[error("{0}")]
    BadValue(String),
    #[error("model `{0}` is not configured")]
    ModelNotConfigured(ModelName),
    #[error("model `{0}` is disabled")]
    ModelDisabled(ModelName),
    /// A reload added the model, and it starts at the next restart.
    #[error("model `{0}` is added at restart")]
    ModelAddedAtRestart(ModelName),
    #[error("model `{model}` has no label `{label}`")]
    UnknownLabel { model: ModelName, label: String },
    #[error("model `{model}` has two labels named `{label}` (ids {}, {})", ids[0], ids[1])]
    SameLabelName {
        model: ModelName,
        label: String,
        /// The first two labels of that name.
        ids: [u32; 2],
    },
    #[error(
        "model `{model}` has no trigger for `{label}`; set `trigger`{}",
        if *blocklist { ", such as 1 - max_distance / 256" } else { "" }
    )]
    NoTrigger {
        model: ModelName,
        label: String,
        blocklist: bool,
    },
    #[error("model `{0}` is screened twice")]
    ScreenedTwice(ModelName),
    #[error("model `{0}` can't be a screen; the name is reserved")]
    ReservedScreen(ModelName),
    #[error("must not be empty")]
    Empty,
    #[error("`{0}` is there twice")]
    Twice(String),
    #[error("`{0}` is not a name: {rule}", rule = ParseNameError)]
    NotAName(String),
    #[error("label id `{label}` names {group}; a set about the subject can't judge that")]
    SensitiveLabelId { label: String, group: &'static str },
    #[error("`{0}` is reserved")]
    ReservedTier(String),
    #[error("must be from 1 to 100, not {0}")]
    SeverityOutOfRange(u32),
    #[error("must be at least 1")]
    BelowOne,
    /// A score that decides something, where 0 would always hold.
    #[error("must be above 0 and at most 1, not {0}")]
    ScoreOutOfRange(f32),
    #[error("must be from 0 to 1, not {0}")]
    StopThresholdOutOfRange(f32),
    #[error("must be from 0 to 1, not {0}")]
    RateOutOfRange(f64),
    #[error("not allowed in a `single` set")]
    NotInSingleSet,
    #[error("not allowed in a `multi` set")]
    NotInMultiSet,
    #[error("a `single` set needs `abstain`")]
    NoAbstain,
    #[error("{0} options; a `single` set has at most 26")]
    TooManyOptions(usize),
    #[error("model `{0}` reads text; name the model it reads with `from`")]
    NoFrom(ModelName),
    #[error("model `{0}` takes images; `from` is not allowed")]
    FromOnImageModel(ModelName),
    #[error("model `{0}` gives no text")]
    GivesNoText(ModelName),
    #[error("model `{0}` only reads text; require the model that classifies it, with `from`")]
    OnlyReadsText(ModelName),
    #[error("model `{0}` takes images, not text")]
    TakesImages(ModelName),
    #[error("evidence mixes `{similarity}` (similarity) with `{probability}` (probability)")]
    MixedScales {
        similarity: ModelName,
        probability: ModelName,
    },
    #[error("review_from {review_from} is not below the lowest trigger, {trigger}")]
    ReviewNotBelowTrigger { review_from: f32, trigger: f32 },
    #[error("{score} is below {kept}, the lowest score `{model}` keeps for `{label}`")]
    BelowKept {
        score: f32,
        kept: f32,
        model: ModelName,
        label: String,
    },
    #[error("floor on `{model}`/`{label}` needs that label in `evidence`")]
    FloorWithoutEvidence { model: ModelName, label: String },
    #[error("`review_from` needs `evidence`")]
    ReviewWithoutEvidence,
    #[error("`evidence` needs `severity`")]
    EvidenceWithoutSeverity,
    #[error("`provisional_threshold` is not allowed with `evidence`")]
    ProvisionalWithEvidence,
    #[error("model `{0}` needs `emit_hashes = true`")]
    NoHashes(ModelName),
    #[error("text from `{from}` needs `{injection}` in `require` with `from = \"{from}\"`")]
    TextNotScreened {
        from: ModelName,
        injection: ModelName,
    },
    #[error("text from `{0}` needs an `[injection]` rule")]
    NoInjectionRule(ModelName),
}
