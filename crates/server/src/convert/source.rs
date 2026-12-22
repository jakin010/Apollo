use std::fmt;

use apollo_domain as dom;
use apollo_proto as pb;

/// A request's `Source`: its content, and what the content is expected to be.
#[derive(Debug, PartialEq)]
pub(crate) struct Source {
    pub(crate) content: SourceContent,
    pub(crate) expected_blake3: Option<[u8; 32]>,
    pub(crate) expected_size: Option<u64>,
}

/// Where a source's content comes from.
#[derive(PartialEq)]
pub(crate) enum SourceContent {
    /// Fetched by the engine (a `url`), or inline `text`.
    Input(dom::Input),
    /// Sent inline as `data`; staged to an upload file before submitting.
    Data {
        kind: dom::MediaKind,
        bytes: Vec<u8>,
    },
}

impl TryFrom<pb::Source> for Source {
    type Error = String;

    fn try_from(source: pb::Source) -> Result<Self, String> {
        use pb::source::Content;
        let kind = media_kind_from_proto(source.kind)?;
        let has_fallback = !source.fallback_url.is_empty();
        let content = match source.content {
            Some(Content::Url(_)) if kind == dom::MediaKind::Text => {
                return Err(
                    "text cannot come from a `url`; send it as `text`, as `data`, or with ClassifyStream"
                        .into(),
                );
            }
            Some(Content::Url(url)) if url.is_empty() => return Err("`url` is empty".into()),
            Some(Content::Url(url)) => {
                let url = dom::Url {
                    main: url,
                    fallback: has_fallback.then_some(source.fallback_url),
                };
                SourceContent::Input(match kind {
                    dom::MediaKind::Image => dom::Input::Image(url),
                    dom::MediaKind::Video => dom::Input::Video(url),
                    dom::MediaKind::Audio => dom::Input::Audio(url),
                    dom::MediaKind::Text => unreachable!("rejected above"),
                })
            }
            Some(Content::Data(_) | Content::Text(_)) if has_fallback => {
                return Err("`fallback_url` only applies to a `url`".into());
            }
            Some(Content::Data(bytes)) if bytes.is_empty() => return Err("`data` is empty".into()),
            Some(Content::Data(bytes)) => SourceContent::Data { kind, bytes },
            Some(Content::Text(_)) if kind != dom::MediaKind::Text => {
                return Err("`text` needs `kind` TEXT".into());
            }
            Some(Content::Text(text)) if text.is_empty() => return Err("`text` is empty".into()),
            Some(Content::Text(text)) => SourceContent::Input(dom::Input::Text(text)),
            None => return Err("`source` has no `url`, `data` or `text`".into()),
        };
        Ok(Self {
            content,
            expected_blake3: expected_blake3(source.expected_blake3)?,
            expected_size: expected_size(source.expected_size),
        })
    }
}

// The content is the caller's: of inline `data` only the size is shown.
impl fmt::Debug for SourceContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input(input) => f.debug_tuple("Input").field(input).finish(),
            Self::Data { kind, bytes } => f
                .debug_struct("Data")
                .field("kind", kind)
                .field("bytes", &bytes.len())
                .finish(),
        }
    }
}

pub(crate) fn media_kind_from_proto(kind: i32) -> Result<dom::MediaKind, String> {
    match pb::MediaKind::try_from(kind) {
        Ok(pb::MediaKind::Image) => Ok(dom::MediaKind::Image),
        Ok(pb::MediaKind::Video) => Ok(dom::MediaKind::Video),
        Ok(pb::MediaKind::Audio) => Ok(dom::MediaKind::Audio),
        Ok(pb::MediaKind::Text) => Ok(dom::MediaKind::Text),
        Ok(pb::MediaKind::Unspecified) => Err("`kind` must be IMAGE, VIDEO, AUDIO or TEXT".into()),
        Err(_) => Err(format!("unknown media kind {kind}")),
    }
}

/// An `expected_blake3`: `None` when empty, otherwise exactly 32 bytes.
pub(crate) fn expected_blake3(raw: Vec<u8>) -> Result<Option<[u8; 32]>, String> {
    if raw.is_empty() {
        return Ok(None);
    }
    let len = raw.len();
    raw.try_into()
        .map(Some)
        .map_err(|_| format!("`expected_blake3` must be 32 bytes, not {len}"))
}

/// An `expected_size`: `None` when 0 (not checked).
pub(crate) fn expected_size(raw: u64) -> Option<u64> {
    (raw != 0).then_some(raw)
}
