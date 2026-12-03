use apollo_engine::Database;

pub(crate) trait DatabaseExt {
    /// Why `/readyz/strict` fails for it: `database (no contact 47s)`.
    fn stale_reason(self) -> Option<String>;
}

impl DatabaseExt for Database {
    fn stale_reason(self) -> Option<String> {
        match self {
            Database::Stale { last_contact } => Some(format!(
                "database (no contact {}s)",
                last_contact.elapsed().as_secs()
            )),
            _ => None,
        }
    }
}
