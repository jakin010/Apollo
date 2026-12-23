use std::io::{Error, ErrorKind};

pub(crate) trait IoErrorExt {
    /// Whether this says the file system can't lock files at all (no `flock`,
    /// or NFS without a lock daemon), rather than that one lock failed.
    fn locks_unsupported(&self) -> bool;
}

impl IoErrorExt for Error {
    fn locks_unsupported(&self) -> bool {
        #[cfg(unix)]
        if self.raw_os_error() == Some(libc::ENOLCK) {
            return true;
        }
        self.kind() == ErrorKind::Unsupported
    }
}
