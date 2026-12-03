use std::io;
use std::net::SocketAddr;

use anyhow::anyhow;
use apollo_config::Allowlist;
use tokio::net::TcpListener;

/// A listener's socket, as the allow check sees it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bound {
    pub(crate) local: SocketAddr,
    /// An IPv6 socket that refuses IPv4 peers (`IPV6_V6ONLY`).
    pub(crate) only_v6: bool,
}

impl Bound {
    pub(crate) fn of(listener: &TcpListener) -> io::Result<Self> {
        let local = listener.local_addr()?;
        let only_v6 = local.is_ipv6() && Self::only_v6(listener)?;
        Ok(Self { local, only_v6 })
    }

    /// `list` checked against this socket: an error when no entry can match,
    /// otherwise the warnings to log. Each message starts with `field`.
    pub(crate) fn check(&self, field: &str, list: &Allowlist) -> anyhow::Result<Vec<String>> {
        match list.check_bind(self.local, self.only_v6) {
            Ok(warnings) => Ok(warnings.iter().map(|w| format!("{field}: {w}")).collect()),
            Err(e) => Err(anyhow!("{field}: {e}")),
        }
    }

    /// The line logged at startup and on reload, e.g. `metrics
    /// 0.0.0.0:9464 allows 10.0.0.0/8 (loopback refused)`.
    pub(crate) fn describe(&self, listener: &str, list: Option<&Allowlist>) -> String {
        match list {
            None => format!("{listener} {} allows everyone", self.local),
            Some(list) => match list.loopback_note(self.local, self.only_v6) {
                Some(note) => format!("{listener} {} allows {list} ({note})", self.local),
                None => format!("{listener} {} allows {list}", self.local),
            },
        }
    }

    /// Whether an IPv6 socket refuses IPv4 peers.
    #[cfg(unix)]
    fn only_v6(listener: &TcpListener) -> io::Result<bool> {
        use std::os::fd::AsRawFd;
        let mut value: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: the descriptor is an open socket, and `value` has `len` bytes.
        let rc = unsafe {
            libc::getsockopt(
                listener.as_raw_fd(),
                libc::IPPROTO_IPV6,
                libc::IPV6_V6ONLY,
                (&raw mut value).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(value != 0)
    }

    /// Windows sockets refuse IPv4 peers on IPv6 unless told otherwise.
    #[cfg(not(unix))]
    fn only_v6(_listener: &TcpListener) -> io::Result<bool> {
        Ok(true)
    }
}
