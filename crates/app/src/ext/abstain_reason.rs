use apollo_domain::judgement::AbstainReason;

pub(crate) trait AbstainReasonExt {
    /// The reason in words, for the person at the terminal.
    fn words(self) -> &'static str;
}

impl AbstainReasonExt for AbstainReason {
    fn words(self) -> &'static str {
        match self {
            Self::NoSignal => "no signal",
            Self::NeedsModel => "needs a model",
            Self::LowCoverage => "low coverage",
            Self::Unsure => "unsure",
        }
    }
}
