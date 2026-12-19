/// The authenticated caller of an `Inference` or `Blocklist` RPC, attached to
/// the request's extensions by [`AuthInterceptor`](super::AuthInterceptor). Absent when
/// authentication is disabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The token's subject (`sub` claim).
    pub subject: String,
    /// The `[auth.scopes]` the subject is in when the call arrives.
    pub scopes: Scopes,
}

/// The `[auth.scopes]` a caller holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Scopes {
    /// May read, cancel and delete every task.
    pub admin: bool,
    /// May use the `Blocklist` service.
    pub blocklist: bool,
    /// May submit Classify with the calibration run profile.
    pub calibrator: bool,
}

impl Caller {
    /// Whether this caller may read / cancel / delete `task`: admins, and the
    /// subject that submitted it. Tasks submitted while authentication was
    /// disabled have no owner and are admin-only.
    pub(crate) fn may_access(&self, task: &apollo_domain::Task) -> bool {
        self.scopes.admin || task.owner.as_deref() == Some(self.subject.as_str())
    }

    /// [`Caller::may_access`] for a task of the new engine.
    pub(crate) fn may_access_task(&self, task: &apollo_domain::task::Task) -> bool {
        self.scopes.admin || task.owner.as_deref() == Some(self.subject.as_str())
    }

    /// Whether this caller may submit a Classify run under `profile`: the
    /// calibration profile needs the `calibrator` scope.
    pub(crate) fn may_run(&self, profile: apollo_domain::task::RunProfile) -> bool {
        profile != apollo_domain::task::RunProfile::Calibration || self.scopes.calibrator
    }
}
