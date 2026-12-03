use anyhow::anyhow;

/// Whether a process with `pid` exists (signal 0 probes without signalling).
#[cfg(unix)]
pub(crate) fn is_alive(pid: u32) -> bool {
    // SAFETY: kill() takes only integer arguments and touches no memory of
    // ours; with signal 0 it performs only the existence/permission check.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
pub(crate) fn is_alive(_pid: u32) -> bool {
    true
}

/// Send a graceful-shutdown signal (SIGTERM) to `pid`.
#[cfg(unix)]
pub(crate) fn terminate(pid: u32) -> anyhow::Result<()> {
    // SAFETY: kill() takes only integer arguments and touches no memory of
    // ours, so any pid and signal value is memory-safe.
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    if rc != 0 {
        return Err(anyhow!(
            "could not signal pid {pid}: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn terminate(_pid: u32) -> anyhow::Result<()> {
    Err(anyhow!("`stop` is only supported on Unix platforms"))
}
