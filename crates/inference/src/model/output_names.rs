//! The names a vit or text model's outputs run with.

use apollo_config::{LabelMap, LabelMapError};

use super::hub::config_label_error;
use crate::error::InferenceError;

/// The names a model whose labels come from its repo's `config.json` runs
/// with. An `id2label` that repeats a name still names the outputs, but its
/// names are not the model's labels (F-002 R-13): a client can't look a
/// label up by them, so the catalog lists none and the label download
/// warns.
pub(crate) struct OutputNames {
    pub(crate) names: Vec<String>,
    /// Whether the names follow every rule of [`LabelMap`].
    pub(crate) known: bool,
}

impl OutputNames {
    /// The output names of a model `config.json`'s `id2label`. Any break of
    /// the [`LabelMap`] rules but a repeated name fails, as
    /// [`labels_from_config`](super::labels_from_config) does.
    pub(crate) fn from_config(bytes: &[u8]) -> Result<Self, InferenceError> {
        let names = match LabelMap::from_model_config(bytes) {
            Ok(map) => return Ok(Self::from(&map)),
            Err(LabelMapError::DuplicateName { .. }) => {
                LabelMap::output_names_from_model_config(bytes)
            }
            Err(e) => Err(e),
        };
        names
            .map(|names| Self {
                names,
                known: false,
            })
            .map_err(|e| InferenceError::Config(config_label_error(e)))
    }
}

impl From<&LabelMap> for OutputNames {
    fn from(map: &LabelMap) -> Self {
        Self {
            names: map.names().to_vec(),
            known: true,
        }
    }
}
