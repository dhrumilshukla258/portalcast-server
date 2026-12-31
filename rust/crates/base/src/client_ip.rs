//! The real client address, exactly as src/infra/clientIp.ts finds it: the socket address,
//! or, when that is a trusted proxy (TRUSTED_PROXIES), the last X-Forwarded-For hop that is not.
//! All of them trusted (a client at home, with "private"): the last hop, which our own proxy wrote.
//!
//!   ""                       never trust the header (default)
//!   "private"                trust loopback and RFC1918 / link-local / ULA peers
//!   "10.0.0.5,172.18.0.0/16" explicit addresses or IPv4 CIDRs (IPv6: exact addresses only)

use std::net::IpAddr;

pub fn normalize(ip: &str) -> String {
    let s = ip.trim();
    s.strip_prefix("::ffff:").unwrap_or(s).to_string()
}

fn ipv4_to_int(ip: &str) -> Option<u32> {
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut n: u32 = 0;
    for p in parts {
        let v: u32 = p.parse().ok().filter(|v| *v <= 255)?;
        n = (n << 8) | v;
    }
    Some(n)
}

fn is_ip(s: &str) -> bool {
    s.parse::<IpAddr>().is_ok()
}

fn is_ipv4(s: &str) -> bool {
    s.parse::<std::net::Ipv4Addr>().is_ok()
}

/// clientIp.ts isPrivateIp.
pub fn is_private_ip(raw: &str) -> bool {
    let ip = normalize(raw);
    if ip == "::1" || ip == "127.0.0.1" {
        return true;
    }
    if ip.contains(':') {
        let lower = ip.to_ascii_lowercase();
        return lower.starts_with("fc") || lower.starts_with("fd") || lower.starts_with("fe80");
    }
    let Some(n) = ipv4_to_int(&ip) else {
        return false;
    };
    (n >> 24) == 10
        || (n >> 24) == 127
        || (n >> 20) == (0xac10 >> 4)
        || (n >> 16) == 0xc0a8
        || (n >> 16) == 0xa9fe
}

#[derive(Clone, Debug)]
enum Matcher {
    Private,
    Exact(String),
    V4 { base: u32, mask: u32 },
}

impl Matcher {
    fn matches(&self, ip: &str) -> bool {
        match self {
            Matcher::Private => is_private_ip(ip),
            Matcher::Exact(base) => normalize(ip) == *base,
            Matcher::V4 { base, mask } => {
                ipv4_to_int(&normalize(ip)).is_some_and(|n| n & mask == base & mask)
            }
        }
    }
}

fn cidr(entry: &str) -> Option<Matcher> {
    let (base, bits) = match entry.split_once('/') {
        Some((b, bits)) => (b, Some(bits)),
        None => (entry, None),
    };
    if !is_ip(base) {
        return None;
    }
    let Some(bits) = bits else {
        return Some(Matcher::Exact(base.to_string()));
    };
    let bits: u32 = bits.trim().parse().ok()?;
    if is_ipv4(base) && bits <= 32 {
        let mask = if bits == 0 {
            0
        } else {
            u32::MAX << (32 - bits)
        };
        return Some(Matcher::V4 {
            base: ipv4_to_int(base)?,
            mask,
        });
    }
    None
}

/// The trusted proxies from the setting's text.
#[derive(Clone, Debug, Default)]
pub struct TrustedProxies {
    matchers: Vec<Matcher>,
}

impl TrustedProxies {
    pub fn parse(spec: &str) -> Self {
        let spec = spec.trim();
        let matchers = if spec.is_empty() {
            Vec::new()
        } else if spec.eq_ignore_ascii_case("private") {
            vec![Matcher::Private]
        } else {
            spec.split(',').filter_map(|e| cidr(e.trim())).collect()
        };
        TrustedProxies { matchers }
    }

    pub fn configured(&self) -> bool {
        !self.matchers.is_empty()
    }

    pub fn trusts(&self, ip: &str) -> bool {
        self.matchers.iter().any(|m| m.matches(ip))
    }

    /// clientIp.ts clientIp: `remote` is the socket address, `forwarded` every
    /// X-Forwarded-For value in order.
    pub fn client_ip<'a>(&self, remote: &str, forwarded: impl Iterator<Item = &'a str>) -> String {
        let remote = normalize(remote);
        if !self.configured() || !self.trusts(&remote) {
            return remote;
        }
        let chain: Vec<String> = forwarded
            .flat_map(|v| v.split(','))
            .map(normalize)
            .filter(|s| is_ip(s))
            .collect();
        for hop in chain.iter().rev() {
            if !self.trusts(hop) {
                return hop.clone();
            }
        }
        chain.into_iter().next_back().unwrap_or(remote)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_trusted_proxies_the_socket_address_wins() {
        let t = TrustedProxies::parse("");
        assert_eq!(
            t.client_ip("192.168.1.2", ["203.0.113.9"].into_iter()),
            "192.168.1.2"
        );
    }

    #[test]
    fn private_trusts_the_lan_proxy_and_takes_the_last_untrusted_hop() {
        let t = TrustedProxies::parse("private");
        assert_eq!(
            t.client_ip(
                "::ffff:172.18.0.2",
                ["198.51.100.1, 203.0.113.9, 10.0.0.3"].into_iter()
            ),
            "203.0.113.9"
        );
        assert_eq!(
            t.client_ip("203.0.113.50", ["198.51.100.1"].into_iter()),
            "203.0.113.50"
        );
        assert_eq!(t.client_ip("10.0.0.1", ["junk"].into_iter()), "10.0.0.1");
    }

    /// The same cases as test/client-ip.test.ts.
    #[test]
    fn clients_at_home_behind_the_proxy_are_told_apart() {
        let t = TrustedProxies::parse("private");
        let from = |forwarded: &[&str]| t.client_ip("172.18.0.2", forwarded.iter().copied());
        assert_eq!(from(&["192.168.1.20"]), "192.168.1.20");
        assert_eq!(from(&["192.168.1.21, ::ffff:10.0.0.3"]), "10.0.0.3");
        assert_eq!(from(&["junk, fe80::1%eth0", "fd00::7"]), "fd00::7");
        // Always one that is trusted, so never banned.
        assert!(t.trusts(&from(&["192.168.1.20, 10.0.0.3"])));
        // One from outside still wins, whatever stands before it.
        assert_eq!(from(&["192.168.1.20, 203.0.113.9"]), "203.0.113.9");
        assert_eq!(from(&[]), "172.18.0.2");
        assert_eq!(from(&["", "junk, unknown"]), "172.18.0.2");
        // Not a trusted proxy: the header says nothing.
        assert_eq!(
            t.client_ip("203.0.113.50", ["192.168.1.20"].into_iter()),
            "203.0.113.50"
        );
    }

    #[test]
    fn explicit_addresses_and_cidrs() {
        let t = TrustedProxies::parse("10.0.0.5, 172.18.0.0/16, bad, ::1");
        assert!(t.trusts("10.0.0.5"));
        assert!(!t.trusts("10.0.0.6"));
        assert!(t.trusts("172.18.4.4"));
        assert!(t.trusts("::1"));
        assert!(!t.trusts("172.19.0.1"));
    }

    #[test]
    fn private_ranges() {
        for ip in [
            "10.1.2.3",
            "127.0.0.5",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "169.254.1.1",
            "fd00::1",
            "fe80::1",
            "::1",
        ] {
            assert!(is_private_ip(ip), "{ip}");
        }
        for ip in ["172.32.0.1", "8.8.8.8", "2001:db8::1"] {
            assert!(!is_private_ip(ip), "{ip}");
        }
    }
}
