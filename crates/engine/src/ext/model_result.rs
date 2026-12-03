use apollo_config::ModelConfig;
use apollo_domain::{ModelOutput, ModelResult};

use super::ModelConfigExt;

pub(crate) trait ModelResultExt {
    /// A done result for `output` of `model` (the config the run used): with
    /// what fired and, for `pdq`, whether the input could be checked. `None`
    /// (the model is no longer configured) reports nothing fired.
    fn done_by(model: Option<&ModelConfig>, output: ModelOutput) -> Self;
}

impl ModelResultExt for ModelResult {
    fn done_by(model: Option<&ModelConfig>, output: ModelOutput) -> Self {
        let (triggered_labels, low_quality) = match model {
            Some(model) => model.report(&output),
            None => (Vec::new(), false),
        };
        let mut result = Self::done(output);
        result.triggered_labels = triggered_labels;
        result.low_quality = low_quality;
        result
    }
}
