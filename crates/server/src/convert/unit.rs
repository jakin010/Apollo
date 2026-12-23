use apollo_domain::slot::Unit;
use apollo_domain::subject::FieldName;
use apollo_proto as pb;

/// A unit with a field's name from `field_names`; without a `kind` when the
/// index has no name there.
pub(crate) fn unit_to_proto(unit: Unit, field_names: &[FieldName]) -> pb::Unit {
    let kind = match unit {
        Unit::Part(part) => Some(pb::unit::Kind::Part(part)),
        Unit::Field(index) => field_names
            .get(index as usize)
            .map(|name| pb::unit::Kind::Field(name.to_string())),
    };
    pb::Unit { kind }
}
