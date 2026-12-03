use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Addresses a download may not connect to.
pub(crate) trait IpAddrExt {
    /// Whether the address is private, loopback, link-local, or otherwise non-public.
    fn is_non_public(&self) -> bool;
}

impl IpAddrExt for IpAddr {
    fn is_non_public(&self) -> bool {
        match self {
            IpAddr::V4(v4) => v4.is_non_public(),
            IpAddr::V6(v6) => v6.is_non_public(),
        }
    }
}

impl IpAddrExt for Ipv4Addr {
    fn is_non_public(&self) -> bool {
        let [a, b, c, _] = self.octets();
        self.is_private()
            || self.is_loopback()
            || self.is_link_local()
            || self.is_unspecified()
            || self.is_broadcast()
            || self.is_documentation()
            || self.is_multicast()
            || a == 0 // 0.0.0.0/8 "this network"
            || a >= 240 // 240.0.0.0/4 reserved
            || (a == 100 && (b & 0xc0) == 0x40) // 100.64.0.0/10 CGNAT
            || (a == 198 && (b & 0xfe) == 18) // 198.18.0.0/15 benchmarking
            || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 IETF protocol assignments
    }
}

impl IpAddrExt for Ipv6Addr {
    fn is_non_public(&self) -> bool {
        let s = self.segments();
        // An IPv4 address embedded in IPv6 is judged as that IPv4 address.
        let embedded_v4 =
            |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
        self.is_loopback()
            || self.is_unspecified()
            || self.is_multicast()
            || (s[0] & 0xfe00) == 0xfc00 // fc00::/7 unique-local
            || (s[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
            || (s[0] & 0xffc0) == 0xfec0 // fec0::/10 site-local (deprecated)
            || (s[0] == 0x2001 && s[1] == 0x0db8) // 2001:db8::/32 documentation
            || (s[0] == 0x2001 && s[1] == 0x0000) // 2001::/32 Teredo (obfuscated IPv4)
            // ::ffff:a.b.c.d (mapped) and ::a.b.c.d (compatible)
            || self.to_ipv4().is_some_and(|v4| v4.is_non_public())
            // 64:ff9b::/96 NAT64
            || (s[0] == 0x0064 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0]
                && embedded_v4(s[6], s[7]).is_non_public())
            // 2002::/16 6to4
            || (s[0] == 0x2002 && embedded_v4(s[1], s[2]).is_non_public())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocked(s: &str) -> bool {
        s.parse::<IpAddr>().unwrap().is_non_public()
    }

    #[test]
    fn blocks_non_public_addresses() {
        for ip in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "0.0.0.0",
            "100.64.0.1", "198.18.0.1", "224.0.0.1", "240.0.0.1", "255.255.255.255", "192.0.0.8",
            "::1", "::", "fc00::1", "fd00:ec2::254", "fe80::1", "::ffff:127.0.0.1", "::127.0.0.1",
            "64:ff9b::a9fe:a9fe", // NAT64 of 169.254.169.254
            "2002:7f00:1::",      // 6to4 of 127.0.0.1
            "2001::1", "2001:db8::1", "ff02::1",
        ] {
            assert!(blocked(ip), "{ip} should be blocked");
        }
    }

    #[test]
    fn allows_public_addresses() {
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
            "64:ff9b::808:808", // NAT64 of 8.8.8.8
            "2002:808:808::",   // 6to4 of 8.8.8.8
        ] {
            assert!(!blocked(ip), "{ip} should be allowed");
        }
    }
}
