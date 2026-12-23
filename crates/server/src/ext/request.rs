use apollo_engine::OwnerScope;
use tonic::{Request, Status};

use crate::auth::Caller;

pub(crate) trait RequestExt {
    /// The authenticated caller, or `None` when authentication is disabled.
    fn caller(&self) -> Option<Caller>;

    /// The subject of a caller allowed to use the `Blocklist` service: one in
    /// the `[auth.scopes]` `blocklist` scope. `PERMISSION_DENIED` for anyone else, and when
    /// authentication is disabled (no caller).
    fn blocklist_writer(&self) -> Result<String, Status>;

    /// The owner whose tasks `List` shows this caller: `None` for every
    /// task (an `admin`-scope caller, or authentication disabled), else the
    /// caller's own.
    fn listed_owner(&self) -> Option<Option<String>>;

    /// The tasks this caller may read, as `Caller::may_access` says of one
    /// task: every task for an `admin`-scope caller or with authentication
    /// disabled, else its own.
    fn owner_scope(&self) -> OwnerScope;
}

impl<T> RequestExt for Request<T> {
    fn caller(&self) -> Option<Caller> {
        self.extensions().get::<Caller>().cloned()
    }

    fn blocklist_writer(&self) -> Result<String, Status> {
        match self.extensions().get::<Caller>() {
            Some(c) if c.scopes.blocklist => Ok(c.subject.clone()),
            Some(_) => Err(Status::permission_denied(
                "only the subjects in the `blocklist` scope of [auth.scopes] may use the Blocklist service",
            )),
            None => Err(Status::permission_denied(
                "the Blocklist service needs authentication, which is disabled on this server",
            )),
        }
    }

    fn listed_owner(&self) -> Option<Option<String>> {
        match self.extensions().get::<Caller>() {
            Some(c) if !c.scopes.admin => Some(Some(c.subject.clone())),
            _ => None,
        }
    }

    fn owner_scope(&self) -> OwnerScope {
        match self.extensions().get::<Caller>() {
            Some(c) if !c.scopes.admin => OwnerScope::Owner(c.subject.clone()),
            _ => OwnerScope::All,
        }
    }
}

#[cfg(test)]
mod tests {
    use apollo_domain::task::{RunProfile, Task, TaskKind};

    use super::*;
    use crate::testing::as_caller;

    #[test]
    fn a_callers_scope_reaches_the_tasks_it_may_access() {
        let task = |owner: Option<&str>| {
            let owner = owner.map(str::to_string);
            Task::new("t", TaskKind::Classify, "r", RunProfile::Normal, owner)
        };
        for (subject, admin, scope) in [
            (None, false, OwnerScope::All),
            (Some("ops"), true, OwnerScope::All),
            (Some("alice"), false, OwnerScope::Owner("alice".into())),
        ] {
            let request = as_caller((), subject, admin);
            assert_eq!(request.owner_scope(), scope, "{subject:?}");
            for owner in [Some("alice"), Some("bob"), None] {
                let reached = match request.owner_scope() {
                    OwnerScope::All => true,
                    OwnerScope::Owner(of) => owner == Some(of.as_str()),
                };
                let may = request
                    .caller()
                    .is_none_or(|caller| caller.may_access(&task(owner)));
                assert_eq!(reached, may, "{subject:?} and {owner:?}");
            }
        }
    }
}
