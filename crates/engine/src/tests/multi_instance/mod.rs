//! Several instances sharing one SurrealDB database. Each instance is an
//! [`Engine`] with its own runtime, database connection and cache directory,
//! as separate servers have; only the database is shared. Work is held at
//! exact points (a download that stalls until answered, a held storage write or
//! webhook, a taken slot), so no test sleeps to make something happen, and no
//! model weights are needed. A check that something doesn't happen, or happens
//! soon enough, waits a fixed time.
//!
//! They need a SurrealDB server (see `apollo_storage::testing`); without
//! `APOLLO_TEST_REQUIRE_SURREAL`, a missing URL skips them, and they pass:
//!
//! ```text
//! APOLLO_TEST_SURREAL_URL=ws://127.0.0.1:8000 APOLLO_TEST_SURREAL_USER=root \
//! APOLLO_TEST_SURREAL_PASS=root APOLLO_TEST_REQUIRE_SURREAL=1 \
//! cargo test -p apollo-engine multi_instance -- --include-ignored
//! ```
//!
//! The `#[ignore]`d tests reproduce problems with sharing a database: each
//! asserts the fixed behaviour, so it fails until its fix lands (its ignore
//! reason names the fix), then loses the `#[ignore]`.

mod blocklist;
mod cache;
mod call;
mod cancel;
mod config;
mod contact;
mod data;
mod drain;
mod fleet;
mod hold;
mod instance;
mod log;
mod origin;
mod probe;
mod recovery;
mod sink;
mod startup;
mod takeover;
mod uploads;
mod wait;
mod webhooks;

use call::Call;
use config::{LEASE, SHORT_LEASE, pdq_model};
use fleet::{Fleet, fleet_test};
use hold::{Hold, Holds};
use instance::{Instance, entry, hash_names};
use log::Log;
use origin::{Origin, Reply};
use probe::Probe;
use sink::{FLEET_TARGET, Sink, SinkKind};
use wait::wait_until;
