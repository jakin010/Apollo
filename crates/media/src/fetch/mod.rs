//! Input retrieval. Tries `main`, then `fallback`; local paths and `file://` are
//! used in place, `http(s)://` is downloaded to a temp file under the configured
//! [`FetchLimits`] (allowed schemes, a private-address / SSRF guard, a byte cap
//! and timeouts). Downloads stream straight to disk, so the byte cap bounds disk use, not
//! memory.
//!
//! Local-filesystem inputs are gated by [`FetchLimits::allow_local_files`] and
//! must canonicalize inside one of [`FetchLimits::local_roots`].

mod download;
mod local_media;

#[cfg(test)]
mod tests;

pub use local_media::LocalMedia;
