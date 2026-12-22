use apollo_proto as pb;

use crate::convert::View;

#[test]
fn the_three_views_map_and_unspecified_counts_as_default() {
    assert_eq!(
        View::from_proto(pb::TaskView::Unspecified as i32),
        Ok(View::Default)
    );
    assert_eq!(
        View::from_proto(pb::TaskView::Default as i32),
        Ok(View::Default)
    );
    assert_eq!(View::from_proto(pb::TaskView::Full as i32), Ok(View::Full));
    assert_eq!(
        View::from_proto(pb::TaskView::CurrentThresholds as i32),
        Ok(View::CurrentThresholds)
    );
}

#[test]
fn an_unknown_view_is_refused_naming_it() {
    assert_eq!(View::from_proto(4), Err("`view` 4 is unknown".into()));
    assert_eq!(View::from_proto(-1), Err("`view` -1 is unknown".into()));
}
