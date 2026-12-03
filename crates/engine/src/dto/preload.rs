/// Where a model's load at startup stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preload {
    /// Not pinned: it loads on first use.
    Lazy,
    Loading,
    Loaded,
    /// The first load failed; a later use tries again.
    Failed,
}

impl Preload {
    pub fn name(self) -> &'static str {
        match self {
            Preload::Lazy => "lazy",
            Preload::Loading => "loading",
            Preload::Loaded => "loaded",
            Preload::Failed => "failed",
        }
    }
}
