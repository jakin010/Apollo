//! Shared PDQ blocklists: this instance's copy of each list in the database
//! that its `pdq` models with `hash_source = "database"` match against, kept
//! in step with the database.
//!
//! Each list has a [`ListHandle`]: its copy (a [`PdqHashIndex`](apollo_inference::PdqHashIndex) at a version
//! of the list), or none until it first loads. A task takes the copy once per
//! model run (once per video scan segment), so all of an input is matched
//! against one version; a model whose list never loaded fails as unavailable
//! rather than match against nothing. Handles live in the engine, not in the
//! reloadable snapshot, so a reload keeps them.
//!
//! The copy follows the database:
//! - at startup, [`Engine::load_blocklists`](crate::Engine::load_blocklists) loads every list in full, before
//!   any task runs; a list that can't be read fails the start, and one not
//!   in the database yet stays unloaded until it is created;
//! - every `[blocklist].poll_secs`, each list's header is read, and the
//!   changes after the copy's version are read by `(version, hash)` cursor
//!   until none are left, then published together (a list not loaded yet
//!   loads in full);
//! - a write through this instance applies to its copy before it returns
//!   (read your writes): on the copy directly when the write went to the
//!   copy's list (same epoch) at the version just after the copy's,
//!   otherwise by reading the changes as a poll does. Should that read fail,
//!   or the copy have diverged (below), the write stands but the copy doesn't
//!   have it yet: counted as a failed sync, like a failed poll.
//!
//! Syncs and local applies of a list are serialized, and a copy is only
//! replaced by a higher version. Each database read of a sync waits at most
//! `[database].timeout` (30 s when that is 0), so a sync the database doesn't
//! answer fails rather than hold the list. A list missing from the database
//! is never loaded over the copy: the copy stays, and each pass counts a sync
//! failure until it is back. A list that diverged from the copy (another
//! epoch: recreated, or another database; or a version behind the copy's: a
//! restored database) is never loaded over or merged into the copy either,
//! and that is for good: once seen, by a poll or by a write through this
//! instance, every later pass and write fails and counts until a restart
//! loads the list afresh, even after the database's version catches up with
//! the copy's (its history differs). A restore is only seen while the
//! database's version is behind the copy's (or by a write through this
//! instance); one whose version catches up between two polls isn't, so
//! restart the instances after restoring a database.

mod blocklists;
mod list_handle;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "Step 7 switches AddTaskHashes to it")
)]
pub(crate) mod result_hashes;
mod run_list;
mod task_hashes;

#[cfg(test)]
mod tests;

pub(crate) use blocklists::Blocklists;
pub(crate) use list_handle::ListHandle;
pub(crate) use run_list::RunList;
pub use task_hashes::TaskHashes;
