/// How a rebuild treated each model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistryChanges {
    /// New (or newly enabled) models: a new worker.
    pub added: Vec<String>,
    /// Models whose weights depend on something that changed: a new worker,
    /// which loads on first use.
    pub reloaded: Vec<String>,
    /// Models kept as they were, loaded weights included.
    pub kept: Vec<String>,
    /// Removed (or disabled) models. Their workers finish the work they have,
    /// then exit.
    pub removed: Vec<String>,
}
