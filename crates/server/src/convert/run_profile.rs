use apollo_domain::task::RunProfile;
use apollo_proto as pb;

/// A request's `profile`; UNSPECIFIED counts as NORMAL.
pub(crate) fn run_profile_from_proto(profile: i32) -> Result<RunProfile, String> {
    match pb::RunProfile::try_from(profile) {
        Ok(pb::RunProfile::Unspecified | pb::RunProfile::Normal) => Ok(RunProfile::Normal),
        Ok(pb::RunProfile::Calibration) => Ok(RunProfile::Calibration),
        Err(_) => Err(format!("`profile` {profile} is unknown")),
    }
}
