use apollo_proto as pb;

/// Whether to include per-sample results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    Summary,
    Full,
}

impl View {
    pub(crate) fn from_proto(view: i32) -> Result<Self, String> {
        match pb::legacy::ResultView::try_from(view) {
            Ok(pb::legacy::ResultView::Unspecified | pb::legacy::ResultView::Summary) => {
                Ok(Self::Summary)
            }
            Ok(pb::legacy::ResultView::Full) => Ok(Self::Full),
            Err(_) => Err(format!("unknown result view {view}")),
        }
    }
}
