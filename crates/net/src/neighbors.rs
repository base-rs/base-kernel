// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The neighbor table: the link addresses of next hops, learned through ARP or IPv6 neighbor discovery, and the packets waiting for one.
//!
//! The table is bounded: learned entries expire after `LIFETIME` unless refreshed, and at `CAPACITY` entries the oldest gives way to a new one, so a busy or hostile link cannot grow it without limit. A neighbor still in use when it expires keeps its link address while it is asked again, as Linux's probe state does, so that traffic to it does not stall; it is forgotten only if it does not answer.

use crate::ethernet::MacAddress;
use crate::ipv4::Address;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

/// Packets held for one unresolved neighbor; older ones are dropped beyond this.
pub const PENDING_LIMIT: usize = 8;
/// How long to wait for an answer before asking again, in nanoseconds.
pub const RETRY_INTERVAL: u64 = 1_000_000_000;
/// How many requests to send before giving up on a neighbor and dropping its packets.
pub const ATTEMPTS: u32 = 3;
/// How long a learned link address is trusted without being refreshed, in nanoseconds.
pub const LIFETIME: u64 = 300_000_000_000;
/// The most neighbors the table holds.
pub const CAPACITY: usize = 512;

#[derive(Debug)]
struct Entry<P> {
    mac: Option<MacAddress>,
    /// Packets waiting for `mac`.
    pending: VecDeque<P>,
    /// When `mac` was learned or the last request was sent, and how many requests have been.
    updated: u64,
    attempts: u32,
    /// Whether `mac` has been used since it was learned.
    used: bool,
}

impl<P> Default for Entry<P> {
    fn default() -> Self {
        Self {
            mac: None,
            pending: VecDeque::new(),
            updated: 0,
            attempts: 0,
            used: false,
        }
    }
}

impl<P> Entry<P> {
    /// When the entry next needs attention: a retry, or expiry.
    fn deadline(&self) -> u64 {
        match (self.mac, self.attempts) {
            (Some(_), 0) => self.updated.saturating_add(LIFETIME),
            _ => self.updated.saturating_add(RETRY_INTERVAL),
        }
    }
}

/// The table of neighbors at addresses of type `A`, IPv4 or IPv6, holding packets of type `P` for neighbors being resolved.
#[derive(Debug)]
pub struct Neighbors<P = Vec<u8>, A = Address> {
    entries: BTreeMap<A, Entry<P>>,
}

impl<P, A> Default for Neighbors<P, A> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }
}

/// What resolving a neighbor needs from the caller.
#[derive(Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Send to this link address.
    Known(MacAddress),
    /// The packet is held; ask for the neighbor now if `request`. `dropped` packets were discarded to make room.
    Pending { request: bool, dropped: usize },
}

/// What `expire` found.
#[derive(Debug, PartialEq, Eq)]
pub struct Expiry<A = Address> {
    /// Neighbors to ask again.
    pub retry: Vec<A>,
    /// Packets dropped with neighbors that never answered.
    pub dropped: usize,
}

impl<A> Default for Expiry<A> {
    fn default() -> Self {
        Self {
            retry: Vec::new(),
            dropped: 0,
        }
    }
}

impl<P, A: Ord + Copy> Neighbors<P, A> {
    pub fn lookup(&self, address: A) -> Option<MacAddress> {
        self.entries.get(&address).and_then(|entry| entry.mac)
    }

    /// Whether the table has an entry for `address`, resolved or not.
    pub fn contains(&self, address: A) -> bool {
        self.entries.contains_key(&address)
    }

    /// Make room for a new entry, evicting the entry updated longest ago. Returns the packets it held.
    fn make_room(&mut self) -> usize {
        if self.entries.len() < CAPACITY {
            return 0;
        }
        let oldest = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.updated)
            .map(|(address, _)| *address);
        oldest
            .and_then(|address| self.entries.remove(&address))
            .map_or(0, |entry| entry.pending.len())
    }

    /// Record that `address` is at `mac`, at `now`, returning the packets that were waiting for it, and the packets dropped to make room.
    pub fn learn(&mut self, address: A, mac: MacAddress, now: u64) -> (Vec<P>, usize) {
        let dropped = if self.entries.contains_key(&address) {
            0
        } else {
            self.make_room()
        };
        let entry = self.entries.entry(address).or_default();
        entry.mac = Some(mac);
        entry.updated = now;
        entry.attempts = 0;
        entry.used = false;
        (entry.pending.drain(..).collect(), dropped)
    }

    /// Resolve `address` for `packet`: its link address if known, or else hold the packet until it is.
    pub fn resolve(&mut self, address: A, packet: P, now: u64) -> Resolution {
        if let Some(entry) = self.entries.get_mut(&address)
            && let Some(mac) = entry.mac
        {
            entry.used = true;
            return Resolution::Known(mac);
        }
        let mut dropped = if self.entries.contains_key(&address) {
            0
        } else {
            self.make_room()
        };
        let entry = self.entries.entry(address).or_default();
        if entry.pending.len() == PENDING_LIMIT {
            entry.pending.pop_front();
            dropped += 1;
        }
        entry.pending.push_back(packet);
        let request = entry.attempts == 0;
        if request {
            entry.updated = now;
            entry.attempts = 1;
        }
        Resolution::Pending { request, dropped }
    }

    /// The work due at `now`: neighbors to ask again, either unresolved or in use and learned more than `LIFETIME` ago, and those forgotten, either asked `ATTEMPTS` times without a reply, with their packets, or unused and learned more than `LIFETIME` ago.
    pub fn expire(&mut self, now: u64) -> Expiry<A> {
        let mut expiry = Expiry::default();
        self.entries.retain(|&address, entry| {
            if now < entry.deadline() {
                return true;
            }
            let unused = entry.mac.is_some() && entry.attempts == 0 && !entry.used;
            if unused || entry.attempts == ATTEMPTS {
                expiry.dropped += entry.pending.len();
                return false;
            }
            entry.attempts += 1;
            entry.updated = now;
            expiry.retry.push(address);
            true
        });
        expiry
    }

    /// When `expire` next has work.
    pub fn next_deadline(&self) -> Option<u64> {
        self.entries.values().map(Entry::deadline).min()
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
            Resolution::Pending {
                request: true,
                dropped: 0
            }
        );
        assert_eq!(
            neighbors.resolve(PEER, vec![2], 10),
            Resolution::Pending {
                request: false,
                dropped: 0
            },
            "one request at a time"
        );
        assert_eq!(neighbors.lookup(PEER), None);
        assert!(neighbors.contains(PEER));
        assert_eq!(neighbors.learn(PEER, MAC, 20), (vec![vec![1], vec![2]], 0));
        assert_eq!(neighbors.lookup(PEER), Some(MAC));
        assert_eq!(neighbors.resolve(PEER, vec![3], 30), Resolution::Known(MAC));
        assert_eq!(neighbors.next_deadline(), Some(20 + LIFETIME));
    }

    #[test]
    fn drops_the_oldest_beyond_the_limit() {
        let mut neighbors = Neighbors::default();
        for packet in 0..PENDING_LIMIT as u8 {
            neighbors.resolve(PEER, vec![packet], 0);
        }
        assert_eq!(
            neighbors.resolve(PEER, vec![99], 0),
            Resolution::Pending {
                request: false,
                dropped: 1
            }
        );
        let (flushed, _) = neighbors.learn(PEER, MAC, 0);
        assert_eq!(flushed.len(), PENDING_LIMIT);
        assert_eq!(flushed[0], vec![1]);
    }

    #[test]
    fn asks_again_then_gives_up() {
        let mut neighbors = Neighbors::default();
        neighbors.resolve(PEER, vec![1], 0);
        neighbors.resolve(PEER, vec![2], 0);
        assert_eq!(neighbors.next_deadline(), Some(RETRY_INTERVAL));
        assert_eq!(
            neighbors.expire(RETRY_INTERVAL - 1),
            Expiry::default(),
            "not yet"
        );
        for attempt in 2..=ATTEMPTS {
            let now = u64::from(attempt - 1) * RETRY_INTERVAL;
            assert_eq!(neighbors.expire(now).retry, vec![PEER], "attempt {attempt}");
        }
        assert_eq!(
            neighbors.expire(u64::from(ATTEMPTS) * RETRY_INTERVAL),
            Expiry {
                retry: vec![],
                dropped: 2
            }
        );
        assert_eq!(neighbors.next_deadline(), None, "forgotten");
        assert_eq!(
            neighbors.resolve(PEER, vec![3], 0),
            Resolution::Pending {
                request: true,
                dropped: 0
            },
            "asked afresh"
        );
    }

    #[test]
    fn learned_neighbors_expire_unless_refreshed() {
        let mut neighbors = Neighbors::<Vec<u8>>::default();
        neighbors.learn(PEER, MAC, 0);
        assert_eq!(neighbors.expire(LIFETIME - 1), Expiry::default());
        neighbors.learn(PEER, MAC, LIFETIME - 1);
        assert_eq!(neighbors.expire(LIFETIME), Expiry::default(), "refreshed");
        assert_eq!(
            neighbors.expire(2 * LIFETIME - 1),
            Expiry::default(),
            "forgotten without retries or drops"
        );
        assert_eq!(neighbors.lookup(PEER), None);
    }

    #[test]
    fn asks_again_for_neighbors_in_use_keeping_their_address() {
        let mut neighbors = Neighbors::default();
        neighbors.learn(PEER, MAC, 0);
        assert_eq!(neighbors.resolve(PEER, vec![1], 1), Resolution::Known(MAC));
        assert_eq!(neighbors.expire(LIFETIME).retry, vec![PEER]);
        assert_eq!(neighbors.next_deadline(), Some(LIFETIME + RETRY_INTERVAL));
        assert_eq!(
            neighbors.resolve(PEER, vec![2], LIFETIME),
            Resolution::Known(MAC),
            "still sent while asking"
        );
        // An answer ends the asking.
        neighbors.learn(PEER, MAC, LIFETIME + 1);
        assert_eq!(neighbors.next_deadline(), Some(2 * LIFETIME + 1));
        // Without one, the neighbor is forgotten after the last attempt.
        neighbors.resolve(PEER, vec![3], LIFETIME + 2);
        let mut now = 2 * LIFETIME + 1;
        assert_eq!(neighbors.expire(now).retry, vec![PEER]);
        for _ in 1..ATTEMPTS {
            now += RETRY_INTERVAL;
            assert_eq!(neighbors.expire(now).retry, vec![PEER]);
        }
        now += RETRY_INTERVAL;
        assert_eq!(neighbors.expire(now), Expiry::default());
        assert!(!neighbors.contains(PEER));
    }

    #[test]
    fn evicts_the_oldest_entry_at_capacity() {
        let mut neighbors = Neighbors::default();
        for index in 0..CAPACITY as u32 {
            let address = Address((0x0A00_0000 + index).to_be_bytes());
            neighbors.resolve(address, vec![0], u64::from(index) + 1);
        }
        let oldest = Address(0x0A00_0000u32.to_be_bytes());
        assert!(neighbors.contains(oldest));
        assert_eq!(
            neighbors.learn(PEER, MAC, 1_000),
            (vec![], 1),
            "the oldest entry's packet is dropped"
        );
        assert!(!neighbors.contains(oldest));
        assert_eq!(
            neighbors.resolve(Address([192, 0, 2, 1]), vec![0], 1_000),
            Resolution::Pending {
                request: true,
                dropped: 1
            }
        );
        assert_eq!(neighbors.entries.len(), CAPACITY);
    }
}
