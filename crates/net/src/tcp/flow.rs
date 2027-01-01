// Released under the MIT License.
// Copyright, 2026-2027, by Elijah McPherson.

//! Maps each TCP connection to the shard that owns it.
//!
//! Every shard computes the same answer from the connection's addresses, without asking the others. The hash is the one that network devices use for receive-side scaling (RSS): a Toeplitz hash of a received packet's source address, destination address, source port and destination port. A device with the same key therefore delivers a connection's packets to the receive queue of the shard that owns it.
//!
//! The hash's low bits choose one of 128 buckets, just as they choose an entry of a device's indirection table. The buckets are assigned to the shards in turn.

use core::net::{IpAddr, SocketAddr};

/// The longest input to hash: two IPv6 addresses and two ports.
const INPUT: usize = 36;

/// The key that maps connections to shards.
///
/// Every shard must use the same key, and must keep it while any connection exists, including those in TIME-WAIT.
#[derive(Clone, Copy)]
pub struct FlowKey([u8; Self::LENGTH]);

impl FlowKey {
    /// The length of a key in bytes. This is the length that RSS devices use.
    pub const LENGTH: usize = 40;

    /// How many buckets there are. A device's indirection table must have this many entries, or a multiple. There can be at most this many shards.
    pub const BUCKETS: usize = 128;

    /// Make a key from random `bytes`. They must be random so that a peer cannot aim its connections at one shard.
    ///
    /// This fixes 14 of the key's 320 bits. Without that, some keys leave a shard with no local port that it can use to reach a particular peer: about 1 key in 2,000 with 16 shards. With it, any 128 consecutive ports that start at a multiple of 128 map to 128 different buckets, for every pair of addresses.
    pub fn new(mut bytes: [u8; Self::LENGTH]) -> Self {
        // The key bits that the local port's low 7 bits select for the hash's low 7 bits. The port ends at byte 12 of the input for IPv4, and at byte 36 for IPv6.
        for last in [15, 39] {
            bytes[last] = 0x80 | (bytes[last] & 1);
        }
        Self(bytes)
    }

    /// The key's bytes, to give to a device.
    pub fn bytes(&self) -> &[u8; Self::LENGTH] {
        &self.0
    }

    /// Which of `count` shards owns the connection between `local` and `peer`.
    ///
    /// `local` is this host's address, both for received packets and for connections that this host makes.
    pub fn shard(&self, local: SocketAddr, peer: SocketAddr, count: usize) -> usize {
        let mut input = [0; INPUT];
        let mut length = 0;
        let mut add = |bytes: &[u8]| {
            input[length..length + bytes.len()].copy_from_slice(bytes);
            length += bytes.len();
        };
        for address in [peer, local] {
            match address.ip() {
                IpAddr::V4(ip) => add(&ip.octets()),
                IpAddr::V6(ip) => add(&ip.octets()),
            }
        }
        for address in [peer, local] {
            add(&address.port().to_be_bytes());
        }
        hash(&self.0, &input[..length]) as usize % Self::BUCKETS % count.max(1)
    }
}

/// The Toeplitz hash of `input`: for every bit that is set, XOR in the 32 bits of the key that start at the same position.
fn hash(key: &[u8; FlowKey::LENGTH], input: &[u8]) -> u32 {
    let mut hash = 0;
    for (index, &byte) in input.iter().enumerate() {
        // The 40 bits of the key from this byte on. They contain the 32 bits for each of the byte's 8 bits.
        let window = key[index..index + 5]
            .iter()
            .fold(0, |window: u64, &byte| window << 8 | u64::from(byte));
        for bit in 0..8 {
            if byte & (0x80 >> bit) != 0 {
                hash ^= (window >> (8 - bit)) as u32;
            }
        }
    }
    hash
}

// Kani's proofs.
#[cfg(kani)]
#[path = "flow/kani.rs"]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    /// The key that Microsoft's RSS specification uses for its examples.
    const EXAMPLE: [u8; FlowKey::LENGTH] = [
        0x6d, 0x5a, 0x56, 0xda, 0x25, 0x5b, 0x0e, 0xc2, 0x41, 0x67, 0x25, 0x3d, 0x43, 0xa3, 0x8f,
        0xb0, 0xd0, 0xca, 0x2b, 0xcb, 0xae, 0x7b, 0x30, 0xb4, 0x77, 0xcb, 0x2d, 0xa3, 0x80, 0x30,
        0xf2, 0x0c, 0x6a, 0x42, 0xb7, 0x3b, 0xbe, 0xac, 0x01, 0xfa,
    ];

    fn at(address: &str) -> SocketAddr {
        address.parse().unwrap()
    }

    /// Keys with no bits set, with all bits set, from the specification, and with various patterns.
    fn keys() -> impl Iterator<Item = FlowKey> {
        let patterns = (1..=16u32).map(|seed| {
            core::array::from_fn(|index| {
                ((index as u32 + seed).wrapping_mul(0x9E37_79B9) >> 24) as u8
            })
        });
        [[0; 40], [0xFF; 40], EXAMPLE]
            .into_iter()
            .chain(patterns)
            .map(FlowKey::new)
    }

    #[test]
    fn matches_the_published_examples() {
        // Each packet's destination, source and expected hash.
        for (destination, source, expected) in [
            ("161.142.100.80:1766", "66.9.149.187:2794", 0x51cc_c178),
            ("65.69.140.83:4739", "199.92.111.2:14230", 0xc626_b0ea),
            ("12.22.207.184:38024", "24.19.198.95:12898", 0x5c2b_394a),
            ("209.142.163.6:2217", "38.27.205.30:48228", 0xafc7_327f),
            ("202.188.127.2:1303", "153.39.163.191:44251", 0x10e8_28a2),
            (
                "[3ffe:2501:200:3::1]:1766",
                "[3ffe:2501:200:1fff::7]:2794",
                0x4020_7d3d,
            ),
            (
                "[ff02::1]:4739",
                "[3ffe:501:8::260:97ff:fe40:efab]:14230",
                0xdde5_1bbf,
            ),
            (
                "[fe80::200:f8ff:fe21:67cf]:38024",
                "[3ffe:1900:4545:3:200:f8ff:fe21:67cf]:44251",
                0x02d1_feef,
            ),
        ] {
            let (local, peer) = (at(destination), at(source));
            // With the specification's own key, before `new` fixes any bits. With 128 shards, each shard is a bucket.
            assert_eq!(
                FlowKey(EXAMPLE).shard(local, peer, FlowKey::BUCKETS),
                expected as usize % FlowKey::BUCKETS
            );
            let mut input = Vec::new();
            for address in [peer, local] {
                match address.ip() {
                    IpAddr::V4(ip) => input.extend(ip.octets()),
                    IpAddr::V6(ip) => input.extend(ip.octets()),
                }
            }
            input.extend(peer.port().to_be_bytes());
            input.extend(local.port().to_be_bytes());
            assert_eq!(hash(&EXAMPLE, &input), expected);
        }
    }

    #[test]
    fn any_128_ports_reach_every_bucket() {
        for key in keys() {
            for (local, peer) in [
                ("10.0.0.2:0", "10.0.0.1:80"),
                ("203.0.113.9:0", "198.51.100.77:6379"),
                ("[2001:db8::2]:0", "[2001:db8:1::1]:443"),
            ] {
                let (mut local, peer) = (at(local), at(peer));
                for first in [1024, 49_152, 65_408] {
                    let mut buckets: Vec<usize> = (first..=first + 127)
                        .map(|port| {
                            local.set_port(port);
                            key.shard(local, peer, FlowKey::BUCKETS)
                        })
                        .collect();
                    buckets.sort_unstable();
                    assert!(buckets.into_iter().eq(0..FlowKey::BUCKETS));
                }
            }
        }
    }

    #[test]
    fn assigns_the_buckets_to_the_shards_in_turn() {
        let key = FlowKey::new(EXAMPLE);
        let peer = at("10.0.0.1:80");
        for count in [1, 3, 4, 16] {
            let mut connections = vec![0; count];
            for port in 49_152..=65_535 {
                let local = SocketAddr::new(at("10.0.0.2:0").ip(), port);
                let shard = key.shard(local, peer, count);
                assert_eq!(shard, key.shard(local, peer, FlowKey::BUCKETS) % count);
                connections[shard] += 1;
            }
            // There are 16,384 ephemeral ports, so each bucket has 128.
            for (shard, &connections) in connections.iter().enumerate() {
                let buckets = (shard..FlowKey::BUCKETS).step_by(count).count();
                assert_eq!(connections, 128 * buckets);
            }
        }
        // Zero shards are treated as one.
        assert_eq!(key.shard(at("10.0.0.2:1"), peer, 0), 0);
    }

    #[test]
    fn fixes_only_the_bits_it_needs() {
        for key in keys() {
            assert_eq!(FlowKey::new(*key.bytes()).bytes(), key.bytes());
            assert_eq!([key.bytes()[15] >> 1, key.bytes()[39] >> 1], [0x40; 2]);
        }
    }
}
