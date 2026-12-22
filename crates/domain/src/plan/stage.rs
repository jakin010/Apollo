use serde::{Deserialize, Serialize};

use super::Step;

/// Steps that run at the same time, after every earlier stage is done.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub steps: Vec<Step>,
}
