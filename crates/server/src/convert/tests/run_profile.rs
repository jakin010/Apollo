use apollo_domain::task::RunProfile;
use apollo_proto as pb;

use crate::convert::run_profile_from_proto;

#[test]
fn normal_and_calibration_map_and_unspecified_counts_as_normal() {
    let from = |p: pb::RunProfile| run_profile_from_proto(p as i32);
    assert_eq!(from(pb::RunProfile::Unspecified), Ok(RunProfile::Normal));
    assert_eq!(from(pb::RunProfile::Normal), Ok(RunProfile::Normal));
    assert_eq!(
        from(pb::RunProfile::Calibration),
        Ok(RunProfile::Calibration)
    );
}

#[test]
fn an_unknown_profile_is_refused_naming_the_field() {
    assert_eq!(
        run_profile_from_proto(3),
        Err("`profile` 3 is unknown".into())
    );
}
