/// Whose tasks a call reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerScope {
    /// Every task, also one without an owner.
    All,
    /// Only the tasks of this owner.
    Owner(String),
}

impl OwnerScope {
    /// Whether a task of `owner` is reached.
    pub fn reaches(&self, owner: Option<&str>) -> bool {
        self.owner().is_none_or(|one| owner == Some(one))
    }

    /// The one owner whose tasks are reached; `None` for every task.
    pub(crate) fn owner(&self) -> Option<&str> {
        match self {
            Self::All => None,
            Self::Owner(owner) => Some(owner),
        }
    }
}
