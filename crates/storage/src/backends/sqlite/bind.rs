/// A value bound into a dynamically built query.
pub(super) enum Bind {
    Text(Option<String>),
    Int(i64),
}
