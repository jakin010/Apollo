use std::time::Duration;

use super::Node;

/// A machine as the database knows it, from
/// [`NodeStore`](crate::store::NodeStore).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenNode {
    pub node: Node,
    /// It stopped cleanly, and hasn't started or joined again.
    pub stopped: bool,
    /// How long ago it was last seen, on the database's clock.
    pub unseen_for: Duration,
}

impl SeenNode {
    /// Whether it hasn't been seen for too long, stopped or not.
    pub fn is_gone(&self) -> bool {
        self.unseen_for > Node::GONE_AFTER
    }
}
