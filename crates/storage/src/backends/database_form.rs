use crate::error::{Result, StorageError};

/// The number for what a database's tables hold, in its table
/// `database_form`. An Apollo opens a database of a lower form by bringing it
/// up to its own, once, and refuses one of a higher form.
///
/// | Form | What |
/// |---|---|
/// | 1 | no number: before there was a line |
/// | 2 | places, the line, end times and `nodes` |
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct DatabaseForm(u32);

impl DatabaseForm {
    /// The form this Apollo knows.
    pub(super) const KNOWN: Self = Self(2);

    /// The form a database holds as `stored`, which is `None` where it has no
    /// number. A form above [`DatabaseForm::KNOWN`] is refused.
    pub(super) fn from_stored(stored: Option<i64>) -> Result<Self> {
        let form = match stored {
            None => 1,
            Some(number) => u32::try_from(number)
                .ok()
                .filter(|form| *form > 0)
                .ok_or_else(|| StorageError::Corrupt(format!("the database form {number}")))?,
        };
        if form > Self::KNOWN.0 {
            return Err(StorageError::DatabaseTooNew {
                form,
                known: Self::KNOWN.0,
            });
        }
        Ok(Self(form))
    }

    /// Logs that an update to form 2 left `count` unfinished tasks that read a
    /// local file without a tie to the server that has it.
    pub(super) fn warn_untied(count: usize) {
        if count > 0 {
            tracing::warn!(
                tasks = count,
                "unfinished tasks read a local file, and the database doesn't say on which \
                 server; one that doesn't have it may take and fail them"
            );
        }
    }

    /// The refusal to update a database to the known form while the main
    /// `main` runs on it.
    pub(super) fn in_use(main: String) -> StorageError {
        StorageError::DatabaseInUse {
            form: Self::KNOWN.0,
            main,
        }
    }

    /// The number as it is stored.
    pub(super) fn number(self) -> i64 {
        self.0.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_form_is_a_number_up_to_the_known_one() {
        assert_eq!(DatabaseForm::from_stored(None).unwrap(), DatabaseForm(1));
        for number in 1..=DatabaseForm::KNOWN.number() {
            let form = DatabaseForm::from_stored(Some(number)).unwrap();
            assert_eq!(form.number(), number);
        }
        let error = DatabaseForm::from_stored(Some(3)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "the database has form 3, this Apollo knows 2"
        );
        for number in [0, -1, i64::MAX] {
            let error = DatabaseForm::from_stored(Some(number)).unwrap_err();
            assert!(matches!(error, StorageError::Corrupt(_)), "{error}");
        }
    }
}
