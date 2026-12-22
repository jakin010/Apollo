use apollo_domain::slot::Unit;
use apollo_proto as pb;

pub(crate) fn unit_to_proto(unit: Unit) -> pb::Unit {
    let kind = match unit {
        Unit::Part(part) => pb::unit::Kind::Part(part),
    };
    pb::Unit { kind: Some(kind) }
}
