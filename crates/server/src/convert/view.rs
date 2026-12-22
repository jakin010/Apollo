use apollo_engine::tasks::TaskView;
use apollo_proto as pb;

/// How much of a task `Get` and `Watch` return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    /// Every result, a scan's per-sample results left out.
    Default,
    /// Everything, including every classified sample.
    Full,
    /// As `Default`, with `triggered` and `segments` worked out again
    /// against the thresholds in force now.
    CurrentThresholds,
}

impl View {
    pub(crate) fn from_proto(view: i32) -> Result<Self, String> {
        match pb::TaskView::try_from(view) {
            Ok(pb::TaskView::Unspecified | pb::TaskView::Default) => Ok(Self::Default),
            Ok(pb::TaskView::Full) => Ok(Self::Full),
            Ok(pb::TaskView::CurrentThresholds) => Ok(Self::CurrentThresholds),
            Err(_) => Err(format!("`view` {view} is unknown")),
        }
    }
}

impl From<View> for TaskView {
    fn from(view: View) -> Self {
        match view {
            View::Default => Self::Default,
            View::Full => Self::Full,
            View::CurrentThresholds => Self::CurrentThresholds,
        }
    }
}
