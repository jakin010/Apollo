//! Where uploads are staged, and their limits.

use std::path::PathBuf;
use std::time::Duration;

use super::Engine;
use crate::uploads::Uploads;

impl Engine {
    /// The folder uploads are staged in: `uploads` in the cache base
    /// (`[app].cache_dir`, else the user's cache folder), the base the path
    /// hash cache uses too. Made when the first upload is written.
    pub fn upload_dir(&self) -> PathBuf {
        self.inner.uploads.dir().to_path_buf()
    }

    /// The folder to stage a request's content in.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the Tasks service stages uploads in it")
    )]
    pub(crate) fn uploads(&self) -> &Uploads {
        &self.inner.uploads
    }

    /// How long an upload stream may go without content
    /// (`[limits].upload_idle_timeout`). `None` means no limit.
    pub fn upload_idle_timeout(&self) -> Option<Duration> {
        match self.config().limits.upload_idle_timeout {
            0 => None,
            secs => Some(Duration::from_secs(secs.into())),
        }
    }

    /// Hard cap on accepted upload bytes, mirroring the remote-download cap
    /// (`[limits].max_download`). `None` means unlimited.
    pub fn max_upload_bytes(&self) -> Option<u64> {
        self.live().fetch_limits.max_download_bytes
    }
}
