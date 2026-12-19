pub(crate) trait SqlxErrorExt {
    /// Whether this is SQLite's `SQLITE_BUSY` ("database is locked") or one
    /// of its extended codes, which keep `SQLITE_BUSY` in their low byte.
    fn is_busy(&self) -> bool;
}

impl SqlxErrorExt for sqlx::Error {
    fn is_busy(&self) -> bool {
        matches!(
            self,
            sqlx::Error::Database(error)
                if error.code().and_then(|code| code.parse::<u32>().ok()).is_some_and(|code| code & 0xff == 5)
        )
    }
}
