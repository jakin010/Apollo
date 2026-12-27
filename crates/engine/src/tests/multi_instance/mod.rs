//! Several instances on one database. Each new-path instance is a
//! [`Fixture`](crate::testing::fixture::Fixture) node or the engine handle a
//! server runs (with its load sampler and blocklist poll), with its own
//! runtime, database connection and cache directory, as separate servers
//! have; only the database is shared. Work is held at exact points (a download that
//! stalls until answered, a held store call), so no test sleeps to make
//! something happen, and no model weights are needed: the instances run the
//! tiny test models.
//!
//! The tests run on a SQLite file, then on a SurrealDB database (see
//! `apollo_storage::testing`); without `APOLLO_TEST_REQUIRE_SURREAL`, a
//! missing URL skips the SurrealDB run:
//!
//! ```text
//! APOLLO_TEST_SURREAL_URL=ws://127.0.0.1:8000 APOLLO_TEST_SURREAL_USER=root \
//! APOLLO_TEST_SURREAL_PASS=root APOLLO_TEST_REQUIRE_SURREAL=1 \
//! cargo test -p apollo-engine multi_instance
//! ```

mod blocklist;
mod bulk;
mod cache;
mod call;
mod cancel;
mod config;
mod contact;
mod data;
mod deadline;
mod delete_subject;
mod drain;
mod fleet;
mod hold;
mod instance;
mod judge;
mod kills;
mod log;
mod origin;
mod outage;
mod probe;
mod recovery;
mod sink;
mod startup;
mod takeover;
mod uploads;
mod wait;
mod webhooks;

use call::Call;
use config::{JUDGES, LEASE, NodeConfig, SHORT_LEASE};
use fleet::{Fleet, fleet_test, scratch_fleet_test, shared_fleet_test, shared_scratch_fleet_test};
use hold::{Hold, Holds};
use instance::Instance;
use log::Log;
use origin::{Origin, Reply};
use probe::Probe;
use sink::{Sink, SinkKind};
use wait::{WAIT, wait_until};
