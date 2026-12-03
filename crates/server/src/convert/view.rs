use apollo_proto as pb;

/// Whether to include per-sample results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    Summary,
    Full,
}

pub(crate) fn view_from_proto(view: i32) -> Result<View, String> {
    match pb::ResultView::try_from(view) {
        Ok(pb::ResultView::Unspecified | pb::ResultView::Summary) => Ok(View::Summary),
        Ok(pb::ResultView::Full) => Ok(View::Full),
        Err(_) => Err(format!("unknown result view {view}")),
    }
}
