// Released under the MIT License.
// Copyright, 2027, by Elijah McPherson.

//! Kani's proofs of the flow key. Each holds for every key, every pair of addresses of one family and every port, where the tests try some of each.

use super::{FlowKey, hash};
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Any key that `FlowKey::new` makes.
fn any_key() -> FlowKey {
    FlowKey::new(kani::any())
}

/// Any IPv4 address, with any port.
fn any_ipv4() -> SocketAddr {
    SocketAddr::new(
        IpAddr::V4(Ipv4Addr::from(kani::any::<[u8; 4]>())),
        kani::any(),
    )
}

/// Any IPv6 address, with any port.
fn any_ipv6() -> SocketAddr {
    SocketAddr::new(
        IpAddr::V6(Ipv6Addr::from(kani::any::<[u8; 16]>())),
        kani::any(),
    )
}

/// One bit of the Toeplitz hash, as it is defined: bit `bit` of the result, counted from the most significant, is the sum modulo 2, over the bits that are set in the input, of the key's bit that many places beyond `bit`.
fn toeplitz_bit(key: &[u8; FlowKey::LENGTH], input: &[u8], bit: usize) -> bool {
    let bit_of = |bytes: &[u8], position: usize| bytes[position / 8] >> (7 - position % 8) & 1 == 1;
    let mut sum = false;
    for position in 0..input.len() * 8 {
        sum ^= bit_of(input, position) && bit_of(key, position + bit);
    }
    sum
}

/// Any bit of the hash of `input` under any key, fixed by `new` or not, is as the definition has it.
fn hashes_as_toeplitz_defines(input: &[u8]) {
    let key: [u8; FlowKey::LENGTH] = kani::any();
    let bit: usize = kani::any_where(|bit| *bit < 32);
    assert!(hash(&key, input) >> (31 - bit) & 1 == u32::from(toeplitz_bit(&key, input, bit)));
}

/// Two different local ports of one 128, which starts at a multiple of 128, reach different buckets. So the 128 ports reach all 128 buckets, and each shard has a port to reach the peer from.
fn ports_of_one_128_differ(local: SocketAddr, peer: SocketAddr) {
    let key = any_key();
    let port: u16 = kani::any();
    kani::assume(port != local.port() && port / 128 == local.port() / 128);
    let mut other = local;
    other.set_port(port);
    assert!(key.shard(local, peer, FlowKey::BUCKETS) != key.shard(other, peer, FlowKey::BUCKETS));
}

#[kani::proof]
fn ports_of_one_128_reach_different_buckets_over_ipv4() {
    ports_of_one_128_differ(any_ipv4(), any_ipv4());
}

#[kani::proof]
fn ports_of_one_128_reach_different_buckets_over_ipv6() {
    ports_of_one_128_differ(any_ipv6(), any_ipv6());
}

/// A shard is the connection's bucket, modulo the number of shards, and no shards are taken for one.
fn shard_is_the_bucket_in_turn(local: SocketAddr, peer: SocketAddr) {
    let key = any_key();
    let count: usize = kani::any();
    let bucket = key.shard(local, peer, FlowKey::BUCKETS);
    assert!(bucket < FlowKey::BUCKETS);
    assert!(key.shard(local, peer, count) == bucket % count.max(1));
}

#[kani::proof]
fn gives_the_buckets_to_the_shards_in_turn_over_ipv4() {
    shard_is_the_bucket_in_turn(any_ipv4(), any_ipv4());
}

#[kani::proof]
fn gives_the_buckets_to_the_shards_in_turn_over_ipv6() {
    shard_is_the_bucket_in_turn(any_ipv6(), any_ipv6());
}

/// Addresses of different families make no connection, but they hash, rather than panic.
#[kani::proof]
fn hashes_addresses_of_different_families() {
    shard_is_the_bucket_in_turn(any_ipv4(), any_ipv6());
    shard_is_the_bucket_in_turn(any_ipv6(), any_ipv4());
}

/// `new` changes the top seven bits of two bytes, and nothing else.
#[kani::proof]
fn new_fixes_fourteen_bits() {
    let bytes: [u8; FlowKey::LENGTH] = kani::any();
    let key = FlowKey::new(bytes);
    let index: usize = kani::any_where(|index| *index < FlowKey::LENGTH);
    if index == 15 || index == 39 {
        assert!(key.bytes()[index] == 0x80 | bytes[index] & 1);
    } else {
        assert!(key.bytes()[index] == bytes[index]);
    }
}

/// Over the 12 bytes that IPv4 addresses and ports make.
#[kani::proof]
fn hashes_ipv4_as_toeplitz_defines() {
    hashes_as_toeplitz_defines(&kani::any::<[u8; 12]>());
}

/// And over the 36 bytes that IPv6 addresses and ports make.
#[kani::proof]
fn hashes_ipv6_as_toeplitz_defines() {
    hashes_as_toeplitz_defines(&kani::any::<[u8; 36]>());
}
