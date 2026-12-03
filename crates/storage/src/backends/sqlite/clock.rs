/// Now on the database's clock, in milliseconds (lease times never come from
/// the host).
macro_rules! now_ms {
    () => {
        "CAST(unixepoch('subsec') * 1000 AS INTEGER)"
    };
}
pub(super) use now_ms;
