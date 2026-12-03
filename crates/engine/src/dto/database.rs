/// Whether this instance is in touch with its database.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Database {
    /// Not shared (SQLite), or not open yet.
    #[default]
    NotShared,
    /// In touch; it last answered at `last_contact`.
    Ok { last_contact: std::time::Instant },
    /// Out of touch since about `last_contact`, its last answer.
    Stale { last_contact: std::time::Instant },
}

impl Database {
    /// `ok`, `stale` or `n/a`.
    pub fn name(self) -> &'static str {
        match self {
            Database::NotShared => "n/a",
            Database::Ok { .. } => "ok",
            Database::Stale { .. } => "stale",
        }
    }

    pub fn is_stale(self) -> bool {
        matches!(self, Database::Stale { .. })
    }

    /// When a shared database last answered.
    pub fn last_contact(self) -> Option<std::time::Instant> {
        match self {
            Database::NotShared => None,
            Database::Ok { last_contact } | Database::Stale { last_contact } => Some(last_contact),
        }
    }
}
