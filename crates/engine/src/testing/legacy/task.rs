use std::time::Duration;

/// The claim of a run that crashed: never handed back.
pub(crate) fn crashed_claim() -> apollo_storage::Lease<'static> {
    apollo_storage::Lease {
        token: "crashed",
        node: "gone",
        process: "p",
        ttl: Duration::from_secs(60),
    }
}
