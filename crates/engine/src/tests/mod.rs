//! Engine-level tests: the engine handle on a throwaway database, its models
//! the tiny test models (no weights are downloaded). Those with several
//! instances ([`multi_instance`]) also run on SurrealDB.

mod admission;
mod blocklist;
mod cache;
mod cancel;
mod catalog;
mod cleanup;
mod content_hash;
mod delete;
mod delete_subject;
mod device;
mod downloads;
mod drain;
mod drain_webhooks;
mod f004_database;
mod f005_database;
mod fingerprint;
mod judge;
mod label_fetch;
mod late_runner;
mod lease;
mod line;
mod load;
mod metrics;
mod multi_instance;
mod plan;
mod reload;
mod request_id;
mod shutdown;
mod sources;
mod status;
mod storage_failures;
mod subject_secret;
mod triggers;
mod watch;
mod webhooks;
