// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! How sockets' bindings cover addresses, for both families.
//!
//! Inside the stack, an IPv4 peer's address is IPv4 whichever socket it reaches: IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) are the socket interface's way of naming IPv4 peers to IPv6 sockets, and are converted at that interface, never seen here. A socket bound to IPv6's wildcard, `::`, receives IPv4 too, as a dual-stack socket does on Linux by default; one bound to IPv4's, `0.0.0.0`, or to a particular address, receives only for its family, or that address.

use core::net::IpAddr;

/// The families a binding to `address` receives for: IPv4 (1), IPv6 (2), or both, for IPv6's wildcard.
fn families(address: IpAddr) -> u8 {
    match address {
        IpAddr::V4(_) => 1,
        IpAddr::V6(address) if address.is_unspecified() => 3,
        IpAddr::V6(_) => 2,
    }
}

fn family(address: IpAddr) -> u8 {
    match address {
        IpAddr::V4(_) => 1,
        IpAddr::V6(_) => 2,
    }
}

/// Whether a socket bound to `bound` receives what is sent to `address`, one of this host's: the same address, or a wildcard covering its family.
pub fn covers(bound: IpAddr, address: IpAddr) -> bool {
    bound == address || (bound.is_unspecified() && families(bound) & family(address) != 0)
}

/// Whether a socket bound to `bound` can send from `source`, of the family of a peer it connects or sends to: one of its own family, or either from IPv6's wildcard.
pub fn reaches(bound: IpAddr, source: IpAddr) -> bool {
    if bound.is_unspecified() {
        covers(bound, source)
    } else {
        family(bound) == family(source)
    }
}

/// How closely a socket bound to `bound` matches `address`, which it covers, for choosing among several: its own address before its family's wildcard, before IPv6's wildcard taking IPv4, as Linux chooses.
pub fn closeness(bound: IpAddr, address: IpAddr) -> u8 {
    if bound == address {
        2
    } else if family(bound) == family(address) {
        1
    } else {
        0
    }
}

/// Whether bindings to `a` and to `b`, on one port, would conflict: whether some address would be covered by both.
pub fn overlaps(a: IpAddr, b: IpAddr) -> bool {
    families(a) & families(b) != 0 && (a == b || a.is_unspecified() || b.is_unspecified())
}

/// The wildcard of `address`'s family.
pub fn unspecified(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V4(_) => IpAddr::V4(core::net::Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(core::net::Ipv6Addr::UNSPECIFIED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::net::{Ipv4Addr, Ipv6Addr};

    const ANY4: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    const ANY6: IpAddr = IpAddr::V6(Ipv6Addr::UNSPECIFIED);
    const HOST4: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
    const OTHER4: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3));
    const HOST6: IpAddr = IpAddr::V6(Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 2));

    #[test]
    fn covers_addresses_by_family() {
        assert!(covers(HOST4, HOST4));
        assert!(!covers(HOST4, OTHER4));
        assert!(covers(ANY4, HOST4));
        assert!(!covers(ANY4, HOST6));
        assert!(covers(ANY6, HOST6));
        assert!(covers(ANY6, HOST4), "dual-stack");
        assert!(!covers(HOST6, HOST4));
    }

    #[test]
    fn reaches_peers_of_its_family() {
        assert!(reaches(ANY6, HOST4));
        assert!(reaches(ANY6, HOST6));
        assert!(!reaches(ANY4, HOST6));
        assert!(
            reaches(HOST4, OTHER4),
            "another of its family, as loopback to the interface's address"
        );
        assert!(!reaches(HOST4, HOST6));
        assert!(!reaches(HOST6, HOST4));
    }

    #[test]
    fn prefers_the_closest_binding() {
        assert!(closeness(HOST4, HOST4) > closeness(ANY4, HOST4));
        assert!(closeness(ANY4, HOST4) > closeness(ANY6, HOST4));
        assert_eq!(closeness(ANY6, HOST6), closeness(ANY4, HOST4));
    }

    #[test]
    fn finds_conflicting_bindings() {
        assert!(overlaps(HOST4, HOST4));
        assert!(!overlaps(HOST4, OTHER4));
        assert!(overlaps(ANY4, HOST4));
        assert!(
            overlaps(ANY6, ANY4),
            "IPv6's wildcard takes IPv4's addresses too"
        );
        assert!(overlaps(HOST4, ANY6));
        assert!(!overlaps(HOST6, ANY4));
        assert!(!overlaps(HOST6, HOST4));
        assert!(overlaps(HOST6, ANY6));
        assert_eq!(unspecified(HOST4), ANY4);
        assert_eq!(unspecified(HOST6), ANY6);
    }
}
