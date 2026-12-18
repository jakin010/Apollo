use apollo_domain as dom;
use apollo_proto as pb;

use crate::convert::media_kind_from_proto;

/// Where a request's content comes from.
#[derive(Debug, PartialEq)]
pub(crate) enum Source {
    /// Fetched by the engine.
    Input(dom::Input),
    /// Sent inline; staged to an upload file before submitting.
    Data {
        kind: dom::MediaKind,
        bytes: Vec<u8>,
    },
}

impl Source {
    /// A `ClassifyRequest`'s input: `media`, or inline `text`.
    pub(crate) fn from_classify_input(
        input: Option<pb::legacy::classify_request::Input>,
    ) -> Result<Self, String> {
        use pb::legacy::classify_request::Input;
        match input {
            Some(Input::Media(m)) => Self::from_media(Some(m)),
            Some(Input::Text(t)) if t.is_empty() => Err("`text` is empty".into()),
            Some(Input::Text(t)) => Ok(Self::Input(dom::Input::Text(t))),
            None => Err("request has no `media` or `text`".into()),
        }
    }

    /// A request's `Media`.
    pub(super) fn from_media(media: Option<pb::legacy::Media>) -> Result<Self, String> {
        let media = media.ok_or("request has no `media`")?;
        let kind = media_kind_from_proto(media.kind)?;
        match media.source {
            Some(pb::legacy::media::Source::Url(_)) if kind == dom::MediaKind::Text => Err(
                "text cannot come from a `url`; send it as `text`, as `media.data`, or with ClassifyStream"
                    .into(),
            ),
            Some(pb::legacy::media::Source::Url(url)) if !url.is_empty() => {
                let url = dom::Url {
                    main: url,
                    fallback: (!media.fallback_url.is_empty()).then_some(media.fallback_url),
                };
                Ok(Self::Input(match kind {
                    dom::MediaKind::Image => dom::Input::Image(url),
                    dom::MediaKind::Video => dom::Input::Video(url),
                    dom::MediaKind::Audio => dom::Input::Audio(url),
                    dom::MediaKind::Text => unreachable!("rejected above"),
                }))
            }
            Some(pb::legacy::media::Source::Data(bytes)) if !bytes.is_empty() => {
                if !media.fallback_url.is_empty() {
                    return Err("`media.fallback_url` only applies to a `url`".into());
                }
                Ok(Self::Data { kind, bytes })
            }
            _ => Err("`media` needs a `url` or `data`".into()),
        }
    }
}
