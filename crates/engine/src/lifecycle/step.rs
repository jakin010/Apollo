/// A startup step, in the order they run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Step {
    OpeningDatabase,
    ConfiguringAuth,
    LoadingBlocklists,
    RecoveringTasks,
    LoadingModels,
}

impl Step {
    /// How probes and logs name it: `recovering tasks`.
    pub fn name(self) -> &'static str {
        match self {
            Step::OpeningDatabase => "opening database",
            Step::ConfiguringAuth => "configuring auth",
            Step::LoadingBlocklists => "loading blocklists",
            Step::RecoveringTasks => "recovering tasks",
            Step::LoadingModels => "loading models",
        }
    }
}
