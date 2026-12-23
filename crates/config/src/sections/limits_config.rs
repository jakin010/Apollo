use serde::{Deserialize, Serialize};

use crate::config::defaults;
use crate::values::{parse_size, size_or_default};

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
    /// Max number of parts in a judge request's subject. At least 1.
    pub max_subject_parts: u32,
    /// Max size of a judge request's subject (e.g. `1mb`). Never unlimited.
    pub max_subject_bytes: String,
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
            max_subject_parts: defaults::max_subject_parts(),
            max_subject_bytes: defaults::max_subject_bytes(),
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

    /// `max_subject_bytes` parsed to bytes. `validate` rejects a value that
    /// doesn't parse and `0`; unvalidated, the first gives the default cap and
    /// `0` allows nothing.
    pub fn max_subject_bytes(&self) -> u64 {
        size_or_default(&self.max_subject_bytes, defaults::max_subject_bytes).unwrap_or(0)
    }

    /// Collect the problems of the subject limits. `max_text` and
    /// `max_request_bytes` are only compared with; whether they parse is checked
    /// elsewhere. The bounds hold only with a judge: they must not refuse a
    /// config that judges nothing.
    pub(crate) fn check_subject_limits(&self, has_judges: bool, errs: &mut Vec<String>) {
        if self.max_subject_parts == 0 {
            errs.push("limits.max_subject_parts must be at least 1".into());
        }
        let subject = match parse_size(&self.max_subject_bytes) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                errs.push(
                    "limits.max_subject_bytes must be at least 1 byte; a subject is always limited"
                        .into(),
                );
                return;
            }
            Err(e) => {
                errs.push(format!("limits.max_subject_bytes: {e}"));
                return;
            }
        };
        if !has_judges {
            return;
        }
        if let Ok(Some(text)) = parse_size(&self.max_text)
            && subject < text
        {
            errs.push(format!(
                "limits.max_subject_bytes ({}) is below limits.max_text ({})",
                self.max_subject_bytes, self.max_text
            ));
        }
        if let Ok(Some(request)) = parse_size(&self.max_request_bytes)
            && subject > request
        {
            errs.push(format!(
                "limits.max_subject_bytes ({}) is above limits.max_request_bytes ({})",
                self.max_subject_bytes, self.max_request_bytes
            ));
        }
    }
}
