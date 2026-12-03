use tonic::{Request, Status};

use crate::auth::Caller;

pub(crate) trait RequestExt {
    /// The authenticated caller, or `None` when authentication is disabled.
    fn caller(&self) -> Option<Caller>;

    /// The subject of a caller allowed to use the `Blocklist` service: one listed in
    /// `[auth].blocklist_subjects`. `PERMISSION_DENIED` for anyone else, and when
    /// authentication is disabled (no caller).
    fn blocklist_writer(&self) -> Result<String, Status>;
}

impl<T> RequestExt for Request<T> {
    fn caller(&self) -> Option<Caller> {
        self.extensions().get::<Caller>().cloned()
    }

    fn blocklist_writer(&self) -> Result<String, Status> {
        match self.extensions().get::<Caller>() {
            Some(c) if c.blocklist_writer => Ok(c.subject.clone()),
            Some(_) => Err(Status::permission_denied(
                "only the subjects in [auth].blocklist_subjects may use the Blocklist service",
            )),
            None => Err(Status::permission_denied(
                "the Blocklist service needs authentication, which is disabled on this server",
            )),
        }
    }
}
