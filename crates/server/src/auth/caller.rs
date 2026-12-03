/// The authenticated caller of an `Inference` or `Blocklist` RPC, attached to
/// the request's extensions by [`AuthInterceptor`](super::AuthInterceptor). Absent when
/// authentication is disabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The token's subject (`sub` claim).
    pub subject: String,
    /// Whether the subject is listed in `[auth].admin_subjects` (may access every
    /// task).
    pub admin: bool,
    /// Whether the subject is listed in `[auth].blocklist_subjects` (may use
    /// the `Blocklist` service).
    pub blocklist_writer: bool,
}

impl Caller {
    /// Whether this caller may read / cancel / delete `task`: admins, and the
    /// subject that submitted it. Tasks submitted while authentication was
    /// disabled have no owner and are admin-only.
    pub(crate) fn may_access(&self, task: &apollo_domain::Task) -> bool {
        self.admin || task.owner.as_deref() == Some(self.subject.as_str())
    }
}
