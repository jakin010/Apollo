//! clap command tree: `start` / `stop` / `status` / `reload` / `drain` /
//! `config` / `policy` / keys / `accept-secret`.

mod accept_secret;
mod calibrate;
mod cli;
mod config;
mod drain;
mod hash;
mod keys;
mod policy;
mod reload;
mod start;
mod status;
mod stop;
#[cfg(test)]
mod tests;

pub(crate) use cli::Cli;
