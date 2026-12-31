//! src/infra/privateAddress.ts: addresses a server-side request of an address someone else chose
//! must never reach (this machine, the home network, carrier and test ranges, multicast), and the
//! part of them a home network uses. An IPv4 address written inside an IPv6 one counts as that
//! IPv4 address. rust/tests/cases/images.json (`addresses`) records Node's answers for every
//! spelling its tests use.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

type Range4 = ([u8; 4], u32);

const BLOCKED: [Range4; 11] = [
    ([0, 0, 0, 0], 8),
    ([10, 0, 0, 0], 8),
    ([100, 64, 0, 0], 10),
    ([127, 0, 0, 0], 8),
    ([169, 254, 0, 0], 16),
    ([172, 16, 0, 0], 12),
    ([192, 0, 0, 0], 24),
    ([192, 168, 0, 0], 16),
    ([198, 18, 0, 0], 15),
    ([224, 0, 0, 0], 4),
    ([240, 0, 0, 0], 4),
];

/// 198.18: what a VPN router's name server answers for every host.
const HOME: [Range4; 5] = [
    ([10, 0, 0, 0], 8),
    ([100, 64, 0, 0], 10),
    ([172, 16, 0, 0], 12),
    ([192, 168, 0, 0], 16),
    ([198, 18, 0, 0], 15),
];

fn within(ranges: &[Range4], address: Ipv4Addr) -> bool {
    let address = u32::from(address);
    ranges.iter().any(|(start, bits)| {
        let mask = u32::MAX << (32 - bits);
        address & mask == u32::from_be_bytes(*start)
    })
}

/// The IPv4 address an IPv6 one carries (mapped, compatible, NAT64, 6to4).
fn carried(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let g = address.segments();
    let at = |i: usize| {
        let [a, b] = g[i].to_be_bytes();
        let [c, d] = g[i + 1].to_be_bytes();
        Some(Ipv4Addr::new(a, b, c, d))
    };
    match g {
        // Mapped, also where the rest is zero: the block list reads those as IPv4 too.
        [0, 0, 0, 0, 0, 0xffff, _, _] => at(6),
        // Compatible, but not `::` and `::1`.
        [0, 0, 0, 0, 0, 0, high, low] if high != 0 || low > 1 => at(6),
        [0, 0, 0, 0, 0xffff, 0, _, _] => at(6),
        [0x64, 0xff9b, ..] => at(6),
        [0x2002, ..] => at(1),
        _ => None,
    }
}

/// True for an address that is not on the public internet.
pub fn is_not_public(address: IpAddr) -> bool {
    let six = match address {
        IpAddr::V4(four) => return within(&BLOCKED, four),
        IpAddr::V6(six) => six,
    };
    if let Some(four) = carried(six) {
        return within(&BLOCKED, four);
    }
    let first = six.segments()[0];
    six.is_unspecified()
        || six.is_loopback()
        || first & 0xfe00 == 0xfc00
        || first & 0xffc0 == 0xfe80
        || first & 0xffc0 == 0xfec0
        || first & 0xff00 == 0xff00
}

/// True for an address of a home or container network (never this machine or a link-local one).
pub fn is_home(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(four) => within(&HOME, four),
        IpAddr::V6(six) => match carried(six) {
            Some(four) => within(&HOME, four),
            None => six.segments()[0] & 0xfe00 == 0xfc00,
        },
    }
}

/// True for a public IPv4 address, also one written inside an IPv6 one.
pub fn is_public_v4(address: IpAddr) -> bool {
    let four = match address {
        IpAddr::V4(four) => Some(four),
        IpAddr::V6(six) => carried(six),
    };
    four.is_some_and(|four| !within(&BLOCKED, four))
}

/// True for a link-local address: no server has one, but a cloud's own machine data does (169.254.169.254).
pub fn is_link_local(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(four) => four.is_link_local(),
        IpAddr::V6(six) => match carried(six) {
            Some(four) => four.is_link_local(),
            None => six.segments()[0] & 0xffc0 == 0xfe80,
        },
    }
}

/// An address as Node's net.isIP reads it; an IPv6 one may name an interface (`fe80::1%eth0`),
/// which plays no part in the check. None: text that is not an address (never public, never home).
pub fn parse(text: &str) -> Option<IpAddr> {
    let Some((address, zone)) = text.split_once('%') else {
        return text.parse().ok();
    };
    let named = !zone.is_empty()
        && zone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':'));
    if !named {
        return None;
    }
    address.parse::<Ipv6Addr>().ok().map(IpAddr::V6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_local_addresses_are_told_apart() {
        for (text, is) in [
            ("169.254.169.254", true),
            ("::ffff:169.254.169.254", true),
            ("64:ff9b::a9fe:a9fe", true),
            ("fe80::1%eth0", true),
            ("febf::1", true),
            ("169.253.1.1", false),
            ("192.168.1.5", false),
            ("127.0.0.1", false),
            ("fec0::1", false),
            ("fd12::1", false),
            ("::1", false),
        ] {
            assert_eq!(is_link_local(parse(text).unwrap()), is, "{text}");
        }
    }

    #[test]
    fn every_spelling_is_judged_as_node_judges_it() {
        let file = crate::testing::cases().join("images.json");
        let all: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let cases = all["addresses"].as_array().unwrap();
        for case in cases {
            let address = parse(case["address"].as_str().unwrap());
            assert_eq!(
                address.is_none_or(is_not_public),
                case["notPublic"].as_bool().unwrap(),
                "{case}"
            );
            assert_eq!(
                address.is_some_and(is_home),
                case["home"].as_bool().unwrap(),
                "{case}"
            );
        }
        assert!(cases.len() >= 140, "{} addresses", cases.len());
    }
}
