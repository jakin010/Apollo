use apollo_proto::classify_request::Plan;
use apollo_proto::source::Content;
use apollo_proto::{ClassifyRequest, MediaKind, ModelList, RunProfile, Source, WorkClass};

/// Constructors and chainable setters for [`ClassifyRequest`].
///
/// Each constructor takes the content (a URL, the bytes themselves, or text)
/// plus the models to run, or the name of a configured plan. Models accept
/// anything `Into<String>`, so string literals work:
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
    /// An image fetched from `url`, classified by `models` together.
    #[must_use]
    fn image(url: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>) -> Self;
    /// A video fetched from `url`. Each model (an image classifier with a
    /// `video_strategy`) scans its sampled frames.
    #[must_use]
    fn video(url: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>) -> Self;
    /// An image fetched from `url`, run through the configured plan `plan`.
    #[must_use]
    fn image_plan(url: impl Into<String>, plan: impl Into<String>) -> Self;
    /// A video fetched from `url`, run through the configured plan `plan`.
    #[must_use]
    fn video_plan(url: impl Into<String>, plan: impl Into<String>) -> Self;
    /// Text classified by `models` (text models).
    #[must_use]
    fn text(
        content: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self;
    /// Text run through the configured plan `plan`.
    #[must_use]
    fn text_plan(content: impl Into<String>, plan: impl Into<String>) -> Self;
    /// An image sent inline, classified by `models`. Bounded by the server's
    /// request size limit (`[limits].max_request_bytes`, 4 MiB by default);
    /// stream larger files with
    /// [`Client::classify_stream`](crate::Client::classify_stream). Carries the
    /// content's BLAKE3 and size, so the server checks it received exactly
    /// that, and a repeat of its `request_id` with other content is refused
    /// rather than answered with the earlier task.
    #[must_use]
    fn image_data(
        data: impl Into<Vec<u8>>, models: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self;
    /// A video sent inline (see [`image_data`](Self::image_data) for the size
    /// bound and the expected hash).
    #[must_use]
    fn video_data(
        data: impl Into<Vec<u8>>, models: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self;
    /// Try `url` if the main URL cannot be fetched or decoded. Does nothing on
    /// a request without a URL.
    #[must_use]
    fn fallback(self, url: impl Into<String>) -> Self;
    /// Add a metadata entry, echoed back on the task and in webhooks.
    #[must_use]
    fn metadata(self, key: impl Into<String>, value: impl Into<String>) -> Self;
    /// Idempotency key: resubmitting with it returns the existing task. A
    /// repeat with other content, or whose task was deleted, is refused
    /// (`FAILED_PRECONDITION`).
    #[must_use]
    fn request_id(self, id: impl Into<String>) -> Self;
    /// Wait up to `secs` (at most 300) for the task to finish before returning.
    #[must_use]
    fn wait_seconds(self, secs: u32) -> Self;
    /// How the plan runs (named apart from the generated `profile()` getter).
    /// `Calibration` needs the `calibrator` scope of the server's
    /// `[auth.scopes]`.
    #[must_use]
    fn with_profile(self, profile: RunProfile) -> Self;
    /// `Bulk` marks work that can wait, such as classifying a subject's media
    /// before judging it. Unset is interactive.
    #[must_use]
    fn with_class(self, class: WorkClass) -> Self;
}

impl ClassifyRequestExt for ClassifyRequest {
    fn image(url: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::of(MediaKind::Image, Content::Url(url.into())).with_models(models)
    }

    fn video(url: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::of(MediaKind::Video, Content::Url(url.into())).with_models(models)
    }

    fn image_plan(url: impl Into<String>, plan: impl Into<String>) -> Self {
        Self::of(MediaKind::Image, Content::Url(url.into())).with_plan(plan)
    }

    fn video_plan(url: impl Into<String>, plan: impl Into<String>) -> Self {
        Self::of(MediaKind::Video, Content::Url(url.into())).with_plan(plan)
    }

    fn text(
        content: impl Into<String>, models: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self::of(MediaKind::Text, Content::Text(content.into())).with_models(models)
    }

    fn text_plan(content: impl Into<String>, plan: impl Into<String>) -> Self {
        Self::of(MediaKind::Text, Content::Text(content.into())).with_plan(plan)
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
        if let Some(source) = &mut self.source
            && matches!(source.content, Some(Content::Url(_)))
        {
            source.fallback_url = url.into();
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

    fn with_profile(mut self, profile: RunProfile) -> Self {
        self.profile = profile as i32;
        self
    }

    fn with_class(mut self, class: WorkClass) -> Self {
        self.class = class as i32;
        self
    }
}

/// The shared parts of the [`ClassifyRequestExt`] constructors.
trait RequestParts: Sized {
    fn of(kind: MediaKind, content: Content) -> Self;
    /// `data` sent inline, with its expected BLAKE3 and size.
    fn inline(kind: MediaKind, data: Vec<u8>) -> Self;
    fn with_models(self, models: impl IntoIterator<Item = impl Into<String>>) -> Self;
    fn with_plan(self, plan: impl Into<String>) -> Self;
}

impl RequestParts for ClassifyRequest {
    fn of(kind: MediaKind, content: Content) -> Self {
        Self {
            source: Some(Source {
                kind: kind as i32,
                content: Some(content),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn inline(kind: MediaKind, data: Vec<u8>) -> Self {
        let expected_blake3 = blake3::hash(&data).as_bytes().to_vec();
        let expected_size = data.len() as u64;
        Self {
            source: Some(Source {
                kind: kind as i32,
                content: Some(Content::Data(data)),
                expected_blake3,
                expected_size,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn with_models(mut self, models: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.plan = Some(Plan::Models(ModelList {
            names: models.into_iter().map(Into::into).collect(),
        }));
        self
    }

    fn with_plan(mut self, plan: impl Into<String>) -> Self {
        self.plan = Some(Plan::PlanName(plan.into()));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(req: &ClassifyRequest) -> &Source {
        req.source.as_ref().unwrap()
    }

    #[test]
    fn text_requests_carry_the_text_as_a_text_source() {
        let req = ClassifyRequest::text("you are great", ["toxicity"]);
        assert_eq!(source(&req).kind(), MediaKind::Text);
        assert_eq!(
            source(&req).content,
            Some(Content::Text("you are great".into()))
        );
        assert_eq!(
            ClassifyRequest::text_plan("x", "screen").plan,
            Some(Plan::PlanName("screen".into()))
        );
    }

    #[test]
    fn image_sets_models_url_and_fallback() {
        let req = ClassifyRequest::image("cat.jpg", ["resnet", "vit"]).fallback("file:///cat.jpg");
        let s = source(&req);
        assert_eq!(s.kind(), MediaKind::Image);
        assert_eq!(s.content, Some(Content::Url("cat.jpg".into())));
        assert_eq!(s.fallback_url, "file:///cat.jpg");
        assert_eq!(
            req.plan,
            Some(Plan::Models(ModelList {
                names: vec!["resnet".into(), "vit".into()]
            }))
        );
    }

    #[test]
    fn fallback_does_nothing_without_a_url() {
        let text = ClassifyRequest::text("x", ["m"]).fallback("a.png");
        assert_eq!(source(&text).fallback_url, "");
        let data = ClassifyRequest::image_data(vec![1], ["m"]).fallback("a.png");
        assert_eq!(source(&data).fallback_url, "");
    }

    #[test]
    fn inline_content_carries_its_raw_blake3_and_size() {
        let data = ClassifyRequest::video_data(vec![1, 2, 3], ["m"]);
        let s = source(&data);
        assert_eq!(s.kind(), MediaKind::Video);
        assert_eq!(s.content, Some(Content::Data(vec![1, 2, 3])));
        assert_eq!(s.expected_size, 3);
        assert_eq!(s.expected_blake3, blake3::hash(&[1, 2, 3]).as_bytes());
        assert_eq!(
            source(&ClassifyRequest::image_data(vec![1], ["m"])).kind(),
            MediaKind::Image
        );
    }

    #[test]
    fn url_content_carries_no_expected_hash() {
        let req = ClassifyRequest::image("a", ["m"]);
        assert!(source(&req).expected_blake3.is_empty());
        assert_eq!(source(&req).expected_size, 0);
    }

    #[test]
    fn the_constructors_leave_the_class_unspecified() {
        for req in [
            ClassifyRequest::image("a", ["m"]),
            ClassifyRequest::video_plan("a", "p"),
            ClassifyRequest::text("a", ["m"]),
            ClassifyRequest::image_data(vec![1], ["m"]),
        ] {
            assert_eq!(req.class(), WorkClass::Unspecified);
        }
    }

    #[test]
    fn plan_constructors_name_the_plan_and_the_kind() {
        let p = ClassifyRequest::image_plan("a.png", "moderation");
        assert_eq!(p.plan, Some(Plan::PlanName("moderation".into())));
        assert_eq!(source(&p).kind(), MediaKind::Image);
        assert_eq!(
            source(&ClassifyRequest::video_plan("v.mp4", "p")).kind(),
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
            .with_profile(RunProfile::Calibration)
            .with_class(WorkClass::Bulk);
        assert_eq!(req.metadata.len(), 2);
        assert_eq!(req.request_id, "r");
        assert_eq!(req.wait_seconds, 30);
        assert_eq!(req.profile(), RunProfile::Calibration);
        assert_eq!(req.class(), WorkClass::Bulk);
    }
}
