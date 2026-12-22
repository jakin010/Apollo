use apollo_domain::plan::ValueRef;
use apollo_domain::slot::Unit;
use apollo_domain::subject::FieldName;
use apollo_domain::task::{SkipReason, StepResult, StepState, TaskError};
use apollo_domain::value::Value;
use apollo_proto as pb;

use super::value::{pdq_image, scan, segment};
use crate::convert::{View, step_result_to_proto, unit_to_proto};

pub(super) fn queued(step: &str, model: &str) -> StepResult {
    StepResult::queued(
        Unit::Part(0),
        step.parse().unwrap(),
        model.parse().unwrap(),
        ValueRef::Input,
    )
}

/// A done result with a value, what fired and the model revision.
pub(super) fn done(step: &str, model: &str, value: Value) -> StepResult {
    let mut result = queued(step, model);
    result.state = StepState::Done;
    result.value = Some(value);
    result.triggered = vec![1];
    result.segments = vec![segment()];
    result.mr1 = Some("mr1-abc".into());
    result.complete = true;
    result
}

pub(super) fn gated(step: &str, model: &str, by: &str) -> StepResult {
    let mut result = queued(step, model);
    result.state = StepState::Skipped(SkipReason::Gated {
        by: by.parse().unwrap(),
    });
    result
}

#[test]
fn every_step_state_maps_and_only_a_skipped_step_names_its_gate() {
    let cases = [
        (StepState::Queued, pb::StepState::Queued),
        (StepState::Running, pb::StepState::Running),
        (StepState::Done, pb::StepState::Done),
        (StepState::Failed, pb::StepState::Failed),
        (StepState::Cancelled, pb::StepState::Cancelled),
    ];
    for (state, want) in cases {
        let mut result = queued("nsfw", "nsfw");
        result.state = state;
        let got = step_result_to_proto(result, &[], View::Default);
        assert_eq!(got.state(), want);
        assert_eq!(got.gated_by, "", "{want:?}");
    }
    let got = step_result_to_proto(gated("text", "toxic", "ocr"), &[], View::Default);
    assert_eq!(got.state(), pb::StepState::Skipped);
    assert_eq!(got.gated_by, "ocr");
    assert!(got.value.is_none());
}

#[test]
fn a_done_step_carries_its_value_what_fired_and_its_model_revision() {
    let mut result = done("nsfw", "nsfw_vit", Value::Scan(scan()));
    result.low_quality = true;
    let got = step_result_to_proto(result, &[], View::Default);
    assert_eq!(got.state(), pb::StepState::Done);
    assert_eq!(
        (got.step.as_str(), got.model.as_str()),
        ("nsfw", "nsfw_vit")
    );
    assert_eq!(got.triggered, [1]);
    assert_eq!(got.segments.len(), 1);
    assert_eq!(got.segments[0].name, "nsfw");
    assert_eq!(got.mr1, "mr1-abc");
    assert!(got.low_quality);
    assert!(got.error.is_none());
    assert!(matches!(
        got.value.and_then(|v| v.output),
        Some(pb::value::Output::Scan(_))
    ));
}

#[test]
fn a_step_that_is_not_done_sends_no_value_triggered_revision_or_low_quality() {
    for state in [
        StepState::Queued,
        StepState::Running,
        StepState::Failed,
        StepState::Cancelled,
    ] {
        let mut result = done("nsfw", "nsfw", pdq_image());
        result.state = state.clone();
        result.low_quality = true;
        let got = step_result_to_proto(result, &[], View::Full);
        assert!(got.value.is_none(), "{state:?}");
        assert!(got.triggered.is_empty(), "{state:?}");
        assert_eq!(got.mr1, "", "{state:?}");
        assert!(!got.low_quality, "{state:?}");
    }
}

#[test]
fn a_failed_step_carries_its_error() {
    let mut result = queued("nsfw", "nsfw");
    result.state = StepState::Failed;
    result.error = Some(TaskError::inference("out of memory"));
    let got = step_result_to_proto(result, &[], View::Default);
    let error = got.error.unwrap();
    assert_eq!(error.kind(), pb::ErrorType::Inference);
    assert_eq!(error.message, "out of memory");
}

#[test]
fn a_step_over_the_input_has_an_empty_from_and_one_over_a_step_names_it() {
    let got = step_result_to_proto(queued("ocr", "ocr"), &[], View::Default);
    assert_eq!(got.from, "");
    let mut result = queued("toxic", "toxic");
    result.from = ValueRef::Output("ocr".parse().unwrap());
    assert_eq!(step_result_to_proto(result, &[], View::Default).from, "ocr");
    let mut result = queued("speech", "speech");
    result.from = ValueRef::InputAudio;
    assert_eq!(
        step_result_to_proto(result, &[], View::Default).from,
        "input_audio"
    );
}

#[test]
fn a_part_unit_maps_to_its_index() {
    assert_eq!(
        unit_to_proto(Unit::Part(0), &[]).kind,
        Some(pb::unit::Kind::Part(0))
    );
    assert_eq!(
        unit_to_proto(Unit::Part(3), &[]).kind,
        Some(pb::unit::Kind::Part(3))
    );
    let got = step_result_to_proto(queued("nsfw", "nsfw"), &[], View::Default);
    assert_eq!(got.unit.unwrap().kind, Some(pb::unit::Kind::Part(0)));
}

#[test]
fn a_field_unit_carries_its_own_name_and_an_index_without_one_has_no_kind() {
    let names = ["title".parse().unwrap(), "body".parse().unwrap()];
    let sent = |unit, names: &[FieldName]| {
        let mut result = queued("toxic", "toxic");
        result.unit = unit;
        let got = step_result_to_proto(result, names, View::Default);
        got.unit.expect("a unit").kind
    };
    let field = |name: &str| Some(pb::unit::Kind::Field(name.into()));
    assert_eq!(sent(Unit::Field(0), &names), field("title"));
    assert_eq!(sent(Unit::Field(1), &names), field("body"));
    assert_eq!(
        sent(Unit::Part(1), &names),
        Some(pb::unit::Kind::Part(1)),
        "a part keeps its number"
    );
    assert_eq!(sent(Unit::Field(2), &names), None);
    assert_eq!(sent(Unit::Field(u32::MAX), &names), None);
    assert_eq!(sent(Unit::Field(0), &[]), None);
}

#[test]
fn samples_come_only_in_the_full_view() {
    for (view, want) in [
        (View::Default, 0),
        (View::Full, 3),
        (View::CurrentThresholds, 0),
    ] {
        let got = step_result_to_proto(done("nsfw", "nsfw", Value::Scan(scan())), &[], view);
        let Some(pb::value::Output::Scan(s)) = got.value.and_then(|v| v.output) else {
            panic!("expected a scan");
        };
        assert_eq!(s.samples.len(), want, "{view:?}");
        assert_eq!(s.sample_count, 3, "{view:?}");
    }
}

#[test]
fn a_done_pdq_step_sends_its_hashes_matches_and_list_versions_in_every_view() {
    for view in [View::Default, View::Full, View::CurrentThresholds] {
        let got = step_result_to_proto(done("pdq", "pdq", pdq_image()), &[], view);
        let value = got.value.unwrap();
        assert_eq!(value.hashes.len(), 1, "{view:?}");
        assert_eq!(value.matches.len(), 2, "{view:?}");
        assert_eq!(
            value.list_versions.map(|v| (v.min, v.max)),
            Some((4, 4)),
            "{view:?}"
        );
    }
}
