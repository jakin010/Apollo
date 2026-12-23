/// What one call deleted of a subject.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeletedSubject {
    /// The judge tasks this call deleted, or removed the last data of.
    pub task_ids: Vec<String>,
    /// The sources of those tasks this call deleted, or removed the last data
    /// of.
    pub source_ids: Vec<String>,
    /// Something could not be deleted: the same call again goes on with it.
    pub more: bool,
    /// The caller's judge tasks made under another subject secret, of whatever
    /// subject. A subject key can't be matched to them.
    pub earlier_secret_tasks: u64,
}
