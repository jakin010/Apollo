//! clap command tree: `start` / `stop` / `status` / `reload` / `drain` /
//! `config` / keys.

mod calibrate;
mod cli;
mod config;
mod drain;
mod hash;
mod keys;
mod reload;
mod start;
mod status;
mod stop;
#[cfg(test)]
mod tests;

pub(crate) use cli::Cli;
