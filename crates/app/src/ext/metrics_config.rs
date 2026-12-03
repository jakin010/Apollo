use std::sync::Arc;

use apollo_config::{Allowlist, MetricsConfig};

use super::AllowlistExt;

pub(crate) trait MetricsConfigExt {
    /// `[metrics].allow` parsed: `None` admits everyone.
    fn allowed(&self) -> anyhow::Result<Option<Arc<Allowlist>>>;
}

impl MetricsConfigExt for MetricsConfig {
    fn allowed(&self) -> anyhow::Result<Option<Arc<Allowlist>>> {
        Allowlist::parsed("metrics.allow", self.allowlist())
    }
}
