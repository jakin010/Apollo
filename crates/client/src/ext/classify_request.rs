use apollo_proto::legacy::classify_request::{Input, Run};
use apollo_proto::legacy::media::Source;
use apollo_proto::legacy::{ClassifyRequest, Media, ResultView};
use apollo_proto::{MediaKind, ModelList};

/// Constructors and chainable setters for [`ClassifyRequest`].
///
/// Each constructor takes the content (a URL, the bytes themselves, or text)
/// plus the models to run, or a pipeline name. Models accept anything
/// `Into<String>`, so string literals work:
/// `ClassifyRequest::image("cat.jpg", ["resnet", "vit"])`. The setters fill the
/// optional request fields:
///
/// ```
/// use apollo_client::{ClassifyRequest, ClassifyRequestExt};
/// let req = ClassifyRequest::video("https://example.com/clip.mp4", ["nsfw"])
///     .metadata("ref", "upload-42")
///     .request_id("upload-42")
///     .wait_seconds(30);
/// ```
pub trait ClassifyRequestExt: Sized {
    /// An image fetched from `url`, classified by `models` concurrently.
    #[must_use]
    fn image(url: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>) -> Self;
    /// A video fetched from `url`. Each model (an image classifier with a
    /// `video_strategy`) scans its sampled frames.
    #[must_use]
    fn video(url: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>) -> Self;
    /// An image fetched from `url`, run through the named `[pipelines.<name>]`.
    #[must_use]
    fn image_pipeline(url: impl Into<String>, pipeline: impl Into<String>) -> Self;
    /// A video fetched from `url`, run through the named `[pipelines.<name>]`.
    #[must_use]
    fn video_pipeline(url: impl Into<String>, pipeline: impl Into<String>) -> Self;
    /// Text classified by `models` (text models).
    #[must_use]
    fn text(
        content: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self;
    /// Text run through the named `[pipelines.<name>]`.
    #[must_use]
    fn text_pipeline(content: impl Into<String>, pipeline: impl Into<String>) -> Self;
    /// An image sent inline, classified by `models`. Bounded by the gRPC message
    /// size (4 MiB by default); stream larger files with
    /// [`Client::classify_stream`](crate::Client::classify_stream). Carries the
    /// content's BLAKE3 and size, so a repeat of its `request_id` with other
    /// content is refused rather than answered with the earlier task.
    #[must_use]
    fn image_data(
        data: impl Into<Vec<u8>>, models: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self;
    /// A video sent inline (see [`image_data`](Self::image_data) for the size bound and the
    /// expected hash).
    #[must_use]
    fn video_data(
        data: impl Into<Vec<u8>>, models: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self;
    /// Try `url` if the main URL cannot be fetched or decoded. Does nothing on
    /// a text request, which has no URL.
    #[must_use]
    fn fallback(self, url: impl Into<String>) -> Self;
    /// Add a metadata entry, echoed back on the task and in webhooks.
    #[must_use]
    fn metadata(self, key: impl Into<String>, value: impl Into<String>) -> Self;
    /// Idempotency key: resubmitting with it returns the existing task. A
    /// repeat whose task was deleted is refused (`FAILED_PRECONDITION`) until
    /// retention removes the tombstone.
    #[must_use]
    fn request_id(self, id: impl Into<String>) -> Self;
    /// Wait up to `secs` (at most 300) for the task to finish before returning.
    #[must_use]
    fn wait_seconds(self, secs: u32) -> Self;
    /// Result detail of the returned task (named apart from the generated
    /// `view()` getter).
    #[must_use]
    fn with_view(self, view: ResultView) -> Self;
}

impl ClassifyRequestExt for ClassifyRequest {
    fn image(url: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::media(MediaKind::Image, Source::Url(url.into())).with_models(models)
    }

    fn video(url: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::media(MediaKind::Video, Source::Url(url.into())).with_models(models)
    }

    fn image_pipeline(url: impl Into<String>, pipeline: impl Into<String>) -> Self {
        Self::media(MediaKind::Image, Source::Url(url.into())).with_pipeline(pipeline)
    }

    fn video_pipeline(url: impl Into<String>, pipeline: impl Into<String>) -> Self {
        Self::media(MediaKind::Video, Source::Url(url.into())).with_pipeline(pipeline)
    }

    fn text(
        content: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            input: Some(Input::Text(content.into())),
            ..Default::default()
        }
        .with_models(models)
    }

    fn text_pipeline(content: impl Into<String>, pipeline: impl Into<String>) -> Self {
        Self {
            input: Some(Input::Text(content.into())),
            ..Default::default()
        }
        .with_pipeline(pipeline)
    }

    fn image_data(
        data: impl Into<Vec<u8>>, models: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self::inline(MediaKind::Image, data.into()).with_models(models)
    }

    fn video_data(
        data: impl Into<Vec<u8>>, models: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self::inline(MediaKind::Video, data.into()).with_models(models)
    }

    fn fallback(mut self, url: impl Into<String>) -> Self {
        if let Some(Input::Media(m)) = &mut self.input {
            m.fallback_url = url.into();
        }
        self
    }

    fn metadata(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.metadata.insert(key.into(), value.into());
        self
    }

    fn request_id(mut self, id: impl Into<String>) -> Self {
        self.request_id = id.into();
        self
    }

    fn wait_seconds(mut self, secs: u32) -> Self {
        self.wait_seconds = secs;
        self
    }

    fn with_view(mut self, view: ResultView) -> Self {
        self.view = view as i32;
        self
    }
}

/// The shared parts of the [`ClassifyRequestExt`] constructors.
trait RequestParts: Sized {
    fn media(kind: MediaKind, source: Source) -> Self;
    /// `data` sent inline, with its expected BLAKE3 and size.
    fn inline(kind: MediaKind, data: Vec<u8>) -> Self;
    fn with_models(self, models: impl IntoIterator<Item = impl Into<String>>) -> Self;
    fn with_pipeline(self, pipeline: impl Into<String>) -> Self;
}

impl RequestParts for ClassifyRequest {
    fn media(kind: MediaKind, source: Source) -> Self {
        Self {
            input: Some(Input::Media(Media {
                kind: kind as i32,
                source: Some(source),
                fallback_url: String::new(),
            })),
            ..Default::default()
        }
    }

    fn inline(kind: MediaKind, data: Vec<u8>) -> Self {
        Self {
            expected_blake3: blake3::hash(&data).to_hex().to_string(),
            expected_size: data.len() as u64,
            ..Self::media(kind, Source::Data(data))
        }
    }

    fn with_models(mut self, models: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.run = Some(Run::Models(ModelList {
            names: models.into_iter().map(Into::into).collect(),
        }));
        self
    }

    fn with_pipeline(mut self, pipeline: impl Into<String>) -> Self {
        self.run = Some(Run::Pipeline(pipeline.into()));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(req: &ClassifyRequest) -> &Media {
        match &req.input {
            Some(Input::Media(m)) => m,
            _ => panic!("no media"),
        }
    }

    #[test]
    fn text_requests() {
        let req = ClassifyRequest::text("you are great", ["toxicity"]);
        assert_eq!(req.input, Some(Input::Text("you are great".into())));
        assert_eq!(
            ClassifyRequest::text_pipeline("x", "screen").run,
            Some(Run::Pipeline("screen".into()))
        );
    }

    #[test]
    fn image_sets_models_and_url() {
        let req = ClassifyRequest::image("cat.jpg", ["resnet", "vit"]).fallback("file:///cat.jpg");
        let m = media(&req);
        assert_eq!(m.kind(), MediaKind::Image);
        assert_eq!(m.source, Some(Source::Url("cat.jpg".into())));
        assert_eq!(m.fallback_url, "file:///cat.jpg");
        assert_eq!(
            req.run,
            Some(Run::Models(ModelList {
                names: vec!["resnet".into(), "vit".into()]
            }))
        );
    }

    #[test]
    fn kinds_sources_and_pipelines() {
        assert_eq!(
            media(&ClassifyRequest::video("v", ["m"])).kind(),
            MediaKind::Video
        );
        let data = ClassifyRequest::video_data(vec![1, 2, 3], ["m"]);
        assert_eq!(media(&data).source, Some(Source::Data(vec![1, 2, 3])));
        assert_eq!(
            media(&ClassifyRequest::image_data(vec![1], ["m"])).kind(),
            MediaKind::Image
        );
        // Inline content carries its own hash and size.
        assert_eq!(data.expected_size, 3);
        assert_eq!(
            data.expected_blake3,
            blake3::hash(&[1, 2, 3]).to_hex().to_string()
        );
        assert_eq!(ClassifyRequest::image("a", ["m"]).expected_blake3, "");
        let p = ClassifyRequest::image_pipeline("a.png", "moderation");
        assert_eq!(p.run, Some(Run::Pipeline("moderation".into())));
        assert_eq!(
            media(&ClassifyRequest::video_pipeline("v.mp4", "p")).kind(),
            MediaKind::Video
        );
    }

    #[test]
    fn optional_fields_chain() {
        let req = ClassifyRequest::image("a", ["m"])
            .metadata("ref", "1")
            .metadata("batch", "b")
            .request_id("r")
            .wait_seconds(30)
            .with_view(ResultView::Full);
        assert_eq!(req.metadata.len(), 2);
        assert_eq!(req.request_id, "r");
        assert_eq!(req.wait_seconds, 30);
        assert_eq!(req.view(), ResultView::Full);
    }
}
