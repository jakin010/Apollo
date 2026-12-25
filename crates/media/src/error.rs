//! Media error type.

use std::fmt::Display;
use std::io::ErrorKind;

use crate::ffmpeg::SHORT_TIMEOUT;

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    /// Every source (`main`, then `fallback`) failed. `transient` is set when at
    /// least one source failed in a way a retry could fix (network error, 5xx).
    /// `too_large` is set when a source was over the size limit and `transient`
    /// isn't set. `local_fault` is the first [`MediaError::local_fault`] among
    /// the sources.
    #[error("all sources failed for '{input}': {}", .errors.join("; "))]
    AllSourcesFailed {
        input: String,
        errors: Vec<String>,
        transient: bool,
        too_large: bool,
        local_fault: Option<ErrorKind>,
    },

    /// Reading a file, or writing the temp file of a download
    /// (`writing_temp`).
    #[error("io error: {message}")]
    Io {
        message: String,
        kind: ErrorKind,
        writing_temp: bool,
    },

    /// A network-level failure (DNS, connect, TLS, body read) or a retryable HTTP
    /// status (5xx, 408, 429).
    #[error("http error: {0}")]
    Http(String),

    /// Refused by policy (scheme, SSRF guard, local-file gate) or a
    /// non-retryable HTTP status. Retrying the same request cannot succeed.
    #[error("refused: {0}")]
    Refused(String),

    /// A download over [`max_download_bytes`](crate::dto::FetchLimits::max_download_bytes).
    #[error("too large: {0}")]
    TooLarge(String),

    #[error("could not decode the input: {0}")]
    Decode(String),

    /// ffmpeg or ffprobe failed on the input.
    #[error("{0}")]
    Ffmpeg(String),

    /// ffmpeg or ffprobe could not be started: the server's fault, not the
    /// input's.
    #[error("could not start {program}: {source}")]
    Spawn {
        program: &'static str,
        #[source]
        source: std::io::Error,
    },

    #[error("{program} timed out after {}s", .after.as_secs())]
    Timeout {
        program: &'static str,
        after: std::time::Duration,
    },

    #[error("failed to parse {0}")]
    Parse(String),

    #[error("misconfigured sampling step: {0}")]
    MisconfiguredStep(String),
}

impl MediaError {
    /// Reading the input `what` names failed.
    pub(crate) fn reading(what: impl Display, error: &std::io::Error) -> Self {
        Self::Io {
            message: format!("{what}: {error}"),
            kind: error.kind(),
            writing_temp: false,
        }
    }

    /// Writing a download to its temp file failed, at `what`.
    pub(crate) fn writing_temp(what: impl Display, error: &std::io::Error) -> Self {
        Self::Io {
            message: format!("{what}: {error}"),
            kind: error.kind(),
            writing_temp: true,
        }
    }

    /// What went wrong while Apollo wrote its own temp file: a fault of this
    /// machine. A file of the caller that can't be read is none.
    pub fn local_fault(&self) -> Option<ErrorKind> {
        match self {
            MediaError::AllSourcesFailed { local_fault, .. } => *local_fault,
            MediaError::Io {
                kind,
                writing_temp: true,
                ..
            } => Some(*kind),
            _ => None,
        }
    }

    /// Whether retrying the same request could plausibly succeed.
    pub fn is_transient(&self) -> bool {
        match self {
            MediaError::AllSourcesFailed { transient, .. } => *transient,
            MediaError::Http(_) | MediaError::Io { .. } => true,
            // A pass over a whole video that takes too long does so again.
            MediaError::Timeout { after, .. } => *after <= SHORT_TIMEOUT,
            // Too many processes passes; a program that isn't there doesn't.
            MediaError::Spawn { source, .. } => !matches!(
                source.kind(),
                ErrorKind::NotFound | ErrorKind::PermissionDenied
            ),
            MediaError::Refused(_)
            | MediaError::TooLarge(_)
            | MediaError::Decode(_)
            | MediaError::Ffmpeg(_)
            | MediaError::Parse(_)
            | MediaError::MisconfiguredStep(_) => false,
        }
    }

    /// Whether the input could be reached but its content could not be decoded,
    /// probed, or accepted (as opposed to a failed fetch).
    pub fn is_content_error(&self) -> bool {
        match self {
            MediaError::AllSourcesFailed { too_large, .. } => *too_large,
            _ => matches!(
                self,
                MediaError::TooLarge(_)
                    | MediaError::Decode(_)
                    | MediaError::Ffmpeg(_)
                    | MediaError::Parse(_)
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_video_pass_that_times_out_is_not_retried() {
        let timeout = |after| MediaError::Timeout {
            program: "ffmpeg",
            after,
        };
        assert!(timeout(SHORT_TIMEOUT).is_transient());
        assert!(!timeout(SHORT_TIMEOUT * 30).is_transient());
    }
}
