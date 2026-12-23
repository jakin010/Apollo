//! clap command tree: `start` / `stop` / `status` / `reload` / `drain` /
//! `config` / `policy` / `judge` / keys / `accept-secret`.

mod accept_secret;
mod calibrate;
mod cli;
mod config;
mod curve;
mod drain;
mod file_kind;
mod hash;
mod judge;
mod keys;
mod logging;
mod policy;
mod reload;
mod scratch;
mod start;
mod status;
mod stop;
#[cfg(test)]
mod tests;

pub(crate) use cli::Cli;
