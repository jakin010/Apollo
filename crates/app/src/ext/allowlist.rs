use std::sync::Arc;

use anyhow::anyhow;
use apollo_config::Allowlist;

pub(crate) trait AllowlistExt: Sized {
    /// A config section's `allow` list, as its `allowlist()` parsed it, with
    /// the errors under `field` (`metrics.allow`). `None` admits everyone.
    fn parsed(
        field: &str, list: Result<Option<Self>, Vec<String>>,
    ) -> anyhow::Result<Option<Arc<Self>>>;
}

impl AllowlistExt for Allowlist {
    fn parsed(
        field: &str, list: Result<Option<Self>, Vec<String>>,
    ) -> anyhow::Result<Option<Arc<Self>>> {
        let list = list.map_err(|errs| anyhow!("{field} {}", errs.join("; ")))?;
        Ok(list.map(Arc::new))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_list_is_an_error_under_its_field() {
        let bad = vec!["10.0.0.1/8".to_string(), "localhost".to_string()];
        let err = Allowlist::parsed("health.allow", Allowlist::parse(&bad).map(Some)).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("health.allow `10.0.0.1/8`: host bits are set"),
            "{err}"
        );
        assert!(
            err.to_string().contains("; `localhost`: hostnames"),
            "{err}"
        );
        assert!(
            Allowlist::parsed("health.allow", Ok(None))
                .unwrap()
                .is_none()
        );
    }
}
