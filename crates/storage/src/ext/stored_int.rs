use crate::error::{Result, StorageError};

pub(crate) trait StoredIntExt {
    /// This stored integer as a `T`; one that doesn't fit is corrupt data.
    fn stored<T: TryFrom<i64>>(self) -> Result<T>;
}

impl StoredIntExt for i64 {
    fn stored<T: TryFrom<i64>>(self) -> Result<T> {
        T::try_from(self).map_err(|_| StorageError::Corrupt(format!("the number {self}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_that_does_not_fit_is_corrupt_data() {
        assert_eq!(7i64.stored::<u32>().unwrap(), 7);
        for n in [-1, i64::from(u32::MAX) + 1] {
            let err = n.stored::<u32>().unwrap_err();
            assert!(matches!(err, StorageError::Corrupt(_)), "{err:?}");
        }
    }
}
