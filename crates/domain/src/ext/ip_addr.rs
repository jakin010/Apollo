use std::net::IpAddr;

/// Addresses listeners bind to.
pub trait IpAddrExt {
    /// Whether listeners bound to `self` and `other` can clash on one port:
    /// the same address, or a wildcard that takes the other's connections too
    /// (`::` usually takes IPv4 too; `0.0.0.0` only IPv4).
    fn overlaps(self, other: IpAddr) -> bool;
}

impl IpAddrExt for IpAddr {
    fn overlaps(self, other: IpAddr) -> bool {
        let covers =
            |wild: IpAddr, ip: IpAddr| wild.is_unspecified() && (wild.is_ipv6() || ip.is_ipv4());
        self == other || covers(self, other) || covers(other, self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_overlap_where_one_takes_the_others_connections() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert!(ip("127.0.0.1").overlaps(ip("127.0.0.1")));
        assert!(!ip("::1").overlaps(ip("127.0.0.1")));
        assert!(!ip("10.0.0.5").overlaps(ip("10.0.0.6")));
        assert!(ip("0.0.0.0").overlaps(ip("127.0.0.1")));
        assert!(ip("127.0.0.1").overlaps(ip("0.0.0.0")));
        assert!(!ip("0.0.0.0").overlaps(ip("::1")));
        assert!(ip("::").overlaps(ip("127.0.0.1")));
        assert!(ip("10.0.0.5").overlaps(ip("::")));
        assert!(ip("::").overlaps(ip("0.0.0.0")));
    }
}
