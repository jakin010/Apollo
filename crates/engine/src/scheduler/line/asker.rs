use super::Needs;
use super::bounds::Bounds;

/// What one asker keeps between two walks through the line. It is never
/// stored, and another asker has its own.
#[derive(Default)]
pub(crate) struct Asker {
    pub(super) bounds: Bounds,
    pub(super) needs: Needs,
}
