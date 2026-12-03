//! Daemon lifecycle: the state directory, the PID file, graceful-shutdown
//! signal handling, and sending a shutdown signal to a running instance.

mod pid_file;
mod process;
mod signals;
mod state_dir;

pub(crate) use pid_file::PidFile;
pub(crate) use process::{is_alive, terminate};
pub(crate) use signals::Signals;
pub(crate) use state_dir::{create_private_dir, log_path, state_dir};
