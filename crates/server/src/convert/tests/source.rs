use apollo_domain as dom;
use apollo_proto as pb;
use pb::source::Content;

use crate::convert::{
    Source, SourceContent, expected_blake3, expected_size, media_kind_from_proto,
};

fn source(kind: pb::MediaKind, content: Content, fallback: &str) -> pb::Source {
    pb::Source {
        kind: kind as i32,
        content: Some(content),
        fallback_url: fallback.into(),
        ..Default::default()
    }
}

fn content(source: pb::Source) -> SourceContent {
    Source::try_from(source).unwrap().content
}

fn refusal(source: pb::Source) -> String {
    Source::try_from(source).unwrap_err()
}

#[test]
fn urls_map_to_inputs_by_kind_with_their_fallback() {
    let url = |main: &str, fallback: Option<&str>| dom::Url {
        main: main.into(),
        fallback: fallback.map(Into::into),
    };
    assert_eq!(
        content(source(
            pb::MediaKind::Image,
            Content::Url("http://x/cat.jpg".into()),
            "file:///cat.jpg"
        )),
        SourceContent::Input(dom::Input::Image(url(
            "http://x/cat.jpg",
            Some("file:///cat.jpg")
        )))
    );
    assert_eq!(
        content(source(pb::MediaKind::Video, Content::Url("v".into()), "")),
        SourceContent::Input(dom::Input::Video(url("v", None)))
    );
    assert_eq!(
        content(source(pb::MediaKind::Audio, Content::Url("a".into()), "b")),
        SourceContent::Input(dom::Input::Audio(url("a", Some("b"))))
    );
}

#[test]
fn data_and_text_come_inline() {
    assert_eq!(
        content(source(pb::MediaKind::Video, Content::Data(vec![1, 2]), "")),
        SourceContent::Data {
            kind: dom::MediaKind::Video,
            bytes: vec![1, 2]
        }
    );
    assert_eq!(
        content(source(
            pb::MediaKind::Text,
            Content::Data(b"hi".to_vec()),
            ""
        )),
        SourceContent::Data {
            kind: dom::MediaKind::Text,
            bytes: b"hi".to_vec()
        }
    );
    assert_eq!(
        content(source(
            pb::MediaKind::Text,
            Content::Text("hello".into()),
            ""
        )),
        SourceContent::Input(dom::Input::Text("hello".into()))
    );
}

#[test]
fn text_cannot_come_from_a_url() {
    let err = refusal(source(
        pb::MediaKind::Text,
        Content::Url("https://x/a.txt".into()),
        "",
    ));
    assert!(err.contains("text cannot come from a `url`"), "{err}");
}

#[test]
fn incomplete_or_mismatched_content_is_refused_naming_the_field() {
    let image = pb::MediaKind::Image;
    assert_eq!(
        refusal(pb::Source {
            content: None,
            ..source(image, Content::Url("u".into()), "")
        }),
        "`source` has no `url`, `data` or `text`"
    );
    assert_eq!(
        refusal(source(
            pb::MediaKind::Unspecified,
            Content::Url("u".into()),
            ""
        )),
        "`kind` must be IMAGE, VIDEO, AUDIO or TEXT"
    );
    assert_eq!(
        refusal(source(image, Content::Url(String::new()), "")),
        "`url` is empty"
    );
    assert_eq!(
        refusal(source(image, Content::Data(Vec::new()), "")),
        "`data` is empty"
    );
    assert_eq!(
        refusal(source(
            pb::MediaKind::Text,
            Content::Text(String::new()),
            ""
        )),
        "`text` is empty"
    );
    assert_eq!(
        refusal(source(image, Content::Text("hello".into()), "")),
        "`text` needs `kind` TEXT"
    );
    for inline in [Content::Data(vec![1]), Content::Text("hi".into())] {
        assert_eq!(
            refusal(source(pb::MediaKind::Text, inline, "http://x/b")),
            "`fallback_url` only applies to a `url`"
        );
    }
}

#[test]
fn the_expected_hash_and_size_are_carried() {
    let checked = Source::try_from(pb::Source {
        expected_blake3: (0..32).collect(),
        expected_size: 2,
        ..source(pb::MediaKind::Image, Content::Data(vec![1, 2]), "")
    })
    .unwrap();
    let hash: [u8; 32] = std::array::from_fn(|i| i as u8);
    assert_eq!(checked.expected_blake3, Some(hash));
    assert_eq!(checked.expected_size, Some(2));
    let unchecked =
        Source::try_from(source(pb::MediaKind::Image, Content::Data(vec![1]), "")).unwrap();
    assert_eq!(unchecked.expected_blake3, None);
    assert_eq!(unchecked.expected_size, None);
}

#[test]
fn an_expected_hash_must_be_empty_or_32_bytes() {
    assert_eq!(expected_blake3(Vec::new()), Ok(None));
    assert_eq!(expected_blake3(vec![9; 32]), Ok(Some([9; 32])));
    for len in [1, 31, 33, 64] {
        assert_eq!(
            expected_blake3(vec![0; len]),
            Err(format!("`expected_blake3` must be 32 bytes, not {len}"))
        );
    }
    let err = refusal(pb::Source {
        expected_blake3: vec![0; 64],
        ..source(pb::MediaKind::Image, Content::Url("u".into()), "")
    });
    assert_eq!(err, "`expected_blake3` must be 32 bytes, not 64");
    assert_eq!(expected_size(0), None);
    assert_eq!(expected_size(u64::MAX), Some(u64::MAX));
}

#[test]
fn media_kinds_map_and_unknown_ones_are_refused() {
    assert_eq!(
        media_kind_from_proto(pb::MediaKind::Image as i32),
        Ok(dom::MediaKind::Image)
    );
    assert_eq!(
        media_kind_from_proto(pb::MediaKind::Video as i32),
        Ok(dom::MediaKind::Video)
    );
    assert_eq!(
        media_kind_from_proto(pb::MediaKind::Audio as i32),
        Ok(dom::MediaKind::Audio)
    );
    assert_eq!(
        media_kind_from_proto(pb::MediaKind::Text as i32),
        Ok(dom::MediaKind::Text)
    );
    assert!(media_kind_from_proto(pb::MediaKind::Unspecified as i32).is_err());
    assert_eq!(
        media_kind_from_proto(42),
        Err("unknown media kind 42".into())
    );
}

#[test]
fn debug_of_a_source_shows_the_size_of_its_data_or_text_not_the_content() {
    let data = content(source(
        pb::MediaKind::Image,
        Content::Data(vec![201, 202, 203]),
        "",
    ));
    assert_eq!(format!("{data:?}"), "Data { kind: Image, bytes: 3 }");
    let text = content(source(
        pb::MediaKind::Text,
        Content::Text("s3cret".into()),
        "",
    ));
    assert_eq!(format!("{text:?}"), "Input(Text(6 bytes))");
}
