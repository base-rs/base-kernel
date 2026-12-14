// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The neighbor table: the link addresses of next hops, learned through ARP, and the packets waiting for one.

use crate::ethernet::MacAddress;
use crate::ipv4::Address;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

/// Packets held for one unresolved neighbor; older ones are dropped beyond this.
pub const PENDING_LIMIT: usize = 8;
/// How long to wait for an ARP reply before asking again, in nanoseconds.
pub const RETRY_INTERVAL: u64 = 1_000_000_000;
/// How many requests to send before giving up on a neighbor and dropping its packets.
pub const ATTEMPTS: u32 = 3;

#[derive(Debug, Default)]
struct Entry {
    mac: Option<MacAddress>,
    /// IPv4 packets waiting for `mac`.
    pending: VecDeque<Vec<u8>>,
    /// When the last request was sent, and how many have been.
    requested: u64,
    attempts: u32,
}

#[derive(Debug, Default)]
pub struct Neighbors {
    entries: BTreeMap<Address, Entry>,
}

/// What resolving a neighbor needs from the caller.
#[derive(Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Send to this link address.
    Known(MacAddress),
    /// The packet is held; send an ARP request now if `request`.
    Pending { request: bool },
}

impl Neighbors {
    pub fn lookup(&self, address: Address) -> Option<MacAddress> {
        self.entries.get(&address).and_then(|entry| entry.mac)
    }

    /// Record that `address` is at `mac`, returning the packets that were waiting for it.
    pub fn learn(&mut self, address: Address, mac: MacAddress) -> Vec<Vec<u8>> {
        let entry = self.entries.entry(address).or_default();
        entry.mac = Some(mac);
        entry.attempts = 0;
        entry.pending.drain(..).collect()
    }

    /// Resolve `address` for `packet`: its link address if known, or else hold the packet until it is.
    pub fn resolve(&mut self, address: Address, packet: Vec<u8>, now: u64) -> Resolution {
        let entry = self.entries.entry(address).or_default();
        if let Some(mac) = entry.mac {
            return Resolution::Known(mac);
        }
        if entry.pending.len() == PENDING_LIMIT {
            entry.pending.pop_front();
        }
        entry.pending.push_back(packet);
        let request = entry.attempts == 0;
        if request {
            entry.requested = now;
            entry.attempts = 1;
        }
        Resolution::Pending { request }
    }

    /// The neighbors to ask again at `now`. Neighbors asked `ATTEMPTS` times without a reply are forgotten with their packets.
    pub fn expire(&mut self, now: u64) -> Vec<Address> {
        let mut retry = Vec::new();
        self.entries.retain(|&address, entry| {
            if entry.mac.is_some() || entry.attempts == 0 || now < entry.requested + RETRY_INTERVAL
            {
                return true;
            }
            if entry.attempts == ATTEMPTS {
                return false;
            }
            entry.attempts += 1;
            entry.requested = now;
            retry.push(address);
            true
        });
        retry
    }

    /// When `expire` next has work.
    pub fn next_deadline(&self) -> Option<u64> {
        self.entries
            .values()
            .filter(|entry| entry.mac.is_none() && entry.attempts > 0)
            .map(|entry| entry.requested + RETRY_INTERVAL)
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    const PEER: Address = Address([10, 77, 0, 1]);
    const MAC: MacAddress = MacAddress([2, 0, 0, 0, 0, 1]);

    #[test]
    fn holds_packets_until_learned() {
        let mut neighbors = Neighbors::default();
        assert_eq!(
            neighbors.resolve(PEER, vec![1], 0),
            Resolution::Pending { request: true }
        );
        assert_eq!(
            neighbors.resolve(PEER, vec![2], 10),
            Resolution::Pending { request: false },
            "one request at a time"
        );
        assert_eq!(neighbors.lookup(PEER), None);
        assert_eq!(neighbors.learn(PEER, MAC), vec![vec![1], vec![2]]);
        assert_eq!(neighbors.lookup(PEER), Some(MAC));
        assert_eq!(neighbors.resolve(PEER, vec![3], 20), Resolution::Known(MAC));
        assert_eq!(neighbors.next_deadline(), None);
    }

    #[test]
    fn drops_the_oldest_beyond_the_limit() {
        let mut neighbors = Neighbors::default();
        for packet in 0..=PENDING_LIMIT as u8 {
            neighbors.resolve(PEER, vec![packet], 0);
        }
        let flushed = neighbors.learn(PEER, MAC);
        assert_eq!(flushed.len(), PENDING_LIMIT);
        assert_eq!(flushed[0], vec![1]);
    }

    #[test]
    fn asks_again_then_gives_up() {
        let mut neighbors = Neighbors::default();
        neighbors.resolve(PEER, vec![1], 0);
        assert_eq!(neighbors.next_deadline(), Some(RETRY_INTERVAL));
        assert!(neighbors.expire(RETRY_INTERVAL - 1).is_empty(), "not yet");
        for attempt in 2..=ATTEMPTS {
            let now = u64::from(attempt - 1) * RETRY_INTERVAL;
            assert_eq!(neighbors.expire(now), vec![PEER], "attempt {attempt}");
        }
        assert!(
            neighbors
                .expire(u64::from(ATTEMPTS) * RETRY_INTERVAL)
                .is_empty()
        );
        assert_eq!(neighbors.next_deadline(), None, "forgotten");
        assert_eq!(
            neighbors.resolve(PEER, vec![2], 0),
            Resolution::Pending { request: true },
            "asked afresh"
        );
    }

    #[test]
    fn learned_neighbors_never_expire() {
        let mut neighbors = Neighbors::default();
        neighbors.learn(PEER, MAC);
        assert!(neighbors.expire(u64::MAX / 2).is_empty());
        assert_eq!(neighbors.lookup(PEER), Some(MAC));
    }
}
