use std::time::Duration;

use crate::{Holder, Lease};

/// The claim of a main, for a test that plants a held task: a
/// [`Lease`] that names its holder in place.
#[derive(Debug, Clone, Copy)]
pub struct PlantedLease<'a> {
    pub token: &'a str,
    /// The main's name.
    pub node: &'a str,
    pub process: &'a str,
    pub ttl: Duration,
}

impl<'a> PlantedLease<'a> {
    pub const fn new(token: &'a str, node: &'a str, process: &'a str, ttl: Duration) -> Self {
        Self {
            token,
            node,
            process,
            ttl,
        }
    }

    pub fn holder(&self) -> Holder {
        Holder::Main {
            name: self.node.into(),
            process: self.process.into(),
        }
    }

    /// The lease to give to the store; `holder` is [`holder`](Self::holder)'s.
    pub fn held_by<'b>(&self, holder: &'b Holder) -> Lease<'b>
    where
        'a: 'b,
    {
        Lease {
            token: self.token,
            holder,
            ttl: self.ttl,
        }
    }
}
