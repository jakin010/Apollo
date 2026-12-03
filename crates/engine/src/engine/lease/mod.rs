//! Task leases on the engine's side: which tasks this process runs (and keeps
//! renewing), taking over tasks of instances that stopped, and handing tasks
//! back on a graceful stop. The storage side is `apollo_storage::Lease`.
//!
//! Every run holds a claim: a token written with the task (by the instance
//! that created it, or took it over). Its writes only apply while the claim is
//! still its token, and it renews the claim every third of the lease. With a
//! shared database another instance takes a task over once its lease has
//! lapsed; the old runner, if it still runs, is then fenced out, and stops when
//! its renewal says so. A run that can't get a renewal confirmed for 5/6 of the
//! lease (the database is out of reach) stops before its lease can lapse, and
//! hands its task back once the database answers, so no attempt is counted.

mod contact;
mod hand_back;
mod renewal;
mod run_ctl;
mod running;
mod runs;
mod takeover;

pub(crate) use run_ctl::RunCtl;
pub(crate) use running::Running;
pub(crate) use takeover::{MAX_RESUME_ATTEMPTS, Scope, Takeover};
#[cfg(test)]
pub(crate) use takeover::{PAGE, PASS_PAGES};
