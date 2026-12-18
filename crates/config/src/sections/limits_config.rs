use serde::{Deserialize, Serialize};

use crate::config::defaults;
use crate::values::size_or_default;

/// Safety limits on inputs, fetched or uploaded (SSRF and resource guards).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    /// Max bytes downloaded for a single input (e.g. `512mb`; `0` = unlimited).
    pub max_download: String,
    /// Seconds a download may take to connect: its DNS lookup, TCP and TLS
    /// (`0` = no limit of its own; `read_timeout` then covers connecting too).
    pub connect_timeout: u32,
    /// Seconds a download may wait for the next piece of its content (`0` = no
    /// limit). The first answer may take this and `connect_timeout` together.
    pub read_timeout: u32,
    /// Seconds one download may take altogether (`0` = no limit).
    pub download_timeout: u32,
    /// Seconds a `ClassifyStream` upload may go without content before it is
    /// ended (`0` = no limit). An empty message doesn't count as content.
    pub upload_idle_timeout: u32,
    /// Reject videos longer than this many seconds (`0` = unlimited).
    pub max_video_seconds: u32,
    /// Reject hosts resolving to private / loopback / link-local addresses.
    pub block_private_ips: bool,
    /// URL schemes permitted for remote fetches.
    pub allowed_schemes: Vec<String>,
    /// Allow `file://` and bare local paths as inputs. Off by default; even when
    /// on, a path must resolve inside one of `local_roots`.
    pub allow_local_files: bool,
    /// Directories a local-file input may resolve inside (after canonicalization,
    /// so `..`/symlinks cannot escape). Empty means no local path is permitted.
    pub local_roots: Vec<String>,
    /// Max decoded pixels (`width * height`) for an image, guarding against
    /// decompression bombs. `0` = unlimited.
    pub max_pixels: u64,
    /// Max size of a text input (e.g. `100kb`; `0` = unlimited).
    pub max_text: String,
    /// Max size of one gRPC request message as it arrives (e.g. `4mb`; `0`
    /// = unlimited). Read at startup only.
    pub max_request_bytes: String,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_download: defaults::max_download(),
            connect_timeout: defaults::connect_timeout(),
            read_timeout: defaults::read_timeout(),
            download_timeout: defaults::download_timeout(),
            upload_idle_timeout: defaults::upload_idle_timeout(),
            max_video_seconds: defaults::max_video_seconds(),
            block_private_ips: defaults::block_private_ips(),
            allowed_schemes: defaults::allowed_schemes(),
            allow_local_files: defaults::allow_local_files(),
            local_roots: defaults::local_roots(),
            max_pixels: defaults::max_pixels(),
            max_text: defaults::max_text(),
            max_request_bytes: defaults::max_request_bytes(),
        }
    }
}

impl LimitsConfig {
    /// `max_download` parsed to bytes; `None` means unlimited. `validate`
    /// rejects a value that doesn't parse; unvalidated, it gives the default cap.
    pub fn max_download_bytes(&self) -> Option<u64> {
        size_or_default(&self.max_download, defaults::max_download)
    }

    /// `max_text` parsed to bytes; `None` means unlimited. `validate` rejects
    /// a value that doesn't parse; unvalidated, it gives the default cap.
    pub fn max_text_bytes(&self) -> Option<u64> {
        size_or_default(&self.max_text, defaults::max_text)
    }

    /// `max_request_bytes` parsed to bytes; `None` means unlimited.
    /// `validate` rejects a value that doesn't parse; unvalidated, it gives
    /// the default cap.
    pub fn request_bytes_limit(&self) -> Option<u64> {
        size_or_default(&self.max_request_bytes, defaults::max_request_bytes)
    }
}
