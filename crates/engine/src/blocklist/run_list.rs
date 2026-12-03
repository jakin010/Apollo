use std::sync::Arc;

use apollo_config::ModelConfig;
use apollo_inference::PdqHashIndex;

/// A database list as one model run matches against it: the copy taken for
/// the run, and the model's config at the start of the run, so a reload
/// partway doesn't change how the rest of the input is matched.
pub(crate) struct RunList {
    pub(crate) model: Arc<ModelConfig>,
    pub(crate) copy: Arc<PdqHashIndex>,
}
