use serde::{Deserialize, Serialize};

use super::Prediction;

/// One of a model's labels: the id predictions carry, and its readable name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    pub id: u32,
    pub name: String,
}

impl Label {
    /// Labels whose ids are their positions in `names`.
    pub fn indexed(names: &[String]) -> Vec<Label> {
        names
            .iter()
            .enumerate()
            .map(|(i, name)| Label {
                id: i as u32,
                name: name.clone(),
            })
            .collect()
    }

    pub fn predict(&self, score: f32) -> Prediction {
        Prediction::new(self.id, self.name.clone(), score)
    }
}
