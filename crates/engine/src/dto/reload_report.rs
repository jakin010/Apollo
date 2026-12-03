use super::RegistryChanges;

/// What a reload did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloadReport {
    /// The new config's generation (the startup config is 1).
    pub generation: u64,
    pub models: RegistryChanges,
    /// Settings that changed but only take effect after a restart (they keep
    /// their running values until then), e.g. `app.port`.
    pub restart_required: Vec<String>,
}
