/// Whether a judge can take work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JudgeState {
    Ready,
    /// Its language model is loading again.
    Loading,
    /// It can't take work, and why.
    Unavailable(String),
}

impl JudgeState {
    /// Every state's name, in order.
    pub(crate) const NAMES: [&'static str; 3] = ["ready", "loading", "unavailable"];

    /// Its name in the metrics, `apollo status` and the health answer, without
    /// the reason.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Ready => Self::NAMES[0],
            Self::Loading => Self::NAMES[1],
            Self::Unavailable(_) => Self::NAMES[2],
        }
    }
}
