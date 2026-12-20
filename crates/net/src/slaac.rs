// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! IPv6 stateless address autoconfiguration (RFC 4862), with a host's side of router discovery (RFC 4861, section 6.3): the interface's addresses, its routers, the prefixes on its link, and the DNS servers routers name (RFC 8106).
//!
//! The interface takes a link-local address, then an address in each prefix that routers advertise for it, each from the interface identifier its link address gives (RFC 4291, appendix A), as Linux does by default, so that a host keeps its addresses across restarts. Each address is tentative until a probe for it has gone unanswered for `PROBE_WAIT` (duplicate address detection, RFC 4862, section 5.4); one found to be another's is given up, and with the link-local address, autoconfiguration stops, as section 5.4.5 advises. Routers are asked for advertisements three times, `SOLICITATION_INTERVAL` apart, and then less and less often while none answers (RFC 7559), and again whenever the last router is lost.
//!
//! Configured by hand instead (`Client::fixed`), the interface takes its link-local address and the address it is given, each probed for as above, with the router it is given and the prefix it is in, all for good; it solicits no routers and ignores their advertisements.
//!
//! Like `dhcp::Client`, this does no I/O: the stack hands it advertisements and the time, sends what `poll` says, and takes each `Configuration` it makes, which every shard uses.
//!
//! The link is not trusted: each list is bounded, so that a hostile link cannot grow it without limit, and no advertisement shortens an address's life below two hours (RFC 4862, section 5.5.3).

use crate::ethernet::MacAddress;
use crate::icmpv6::RouterAdvertisement;
use crate::ipv6::{self, Prefix};
use alloc::vec::Vec;
use core::net::Ipv6Addr;

const SECOND: u64 = 1_000_000_000;
/// How long an address stays tentative after its probe (RFC 4861's `RetransTimer`).
pub const PROBE_WAIT: u64 = SECOND;
/// The longest random delay before the first probe and solicitation, so that hosts starting together do not send together (RFC 4861's `MAX_RTR_SOLICITATION_DELAY`).
pub const START_DELAY: u64 = SECOND;
/// The interval between router solicitations at first, and the most it grows to while none is answered (RFC 7559).
pub const SOLICITATION_INTERVAL: u64 = 4 * SECOND;
pub const SOLICITATION_LIMIT: u64 = 3600 * SECOND;
/// How many solicitations go at the first interval before it grows.
const SOLICITATIONS: u32 = 3;
/// The shortest an advertisement may make an address's remaining valid lifetime (RFC 4862, section 5.5.3, rule e).
const TWO_HOURS: u64 = 7200 * SECOND;
/// The most addresses, routers, on-link prefixes and DNS servers held.
pub const ADDRESS_LIMIT: usize = 8;
pub const ROUTER_LIMIT: usize = 8;
pub const PREFIX_LIMIT: usize = 16;
pub const SERVER_LIMIT: usize = 4;

/// When something with a lifetime of `seconds` from `now` ends; `u32::MAX` is never.
fn until(now: u64, seconds: u32) -> u64 {
    match seconds {
        u32::MAX => u64::MAX,
        seconds => now.saturating_add(u64::from(seconds) * SECOND),
    }
}

/// The interface identifier of `mac` (RFC 4291, appendix A): its modified EUI-64.
pub fn identifier(mac: MacAddress) -> u64 {
    let [a, b, c, d, e, f] = mac.0;
    u64::from_be_bytes([a ^ 0x02, b, c, 0xFF, 0xFE, d, e, f])
}

/// An address this host may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Assigned {
    pub address: Ipv6Addr,
    /// The prefix it was made in.
    pub prefix: Prefix,
    /// Whether it may be chosen for new communication; a deprecated one is kept for what already uses it.
    pub preferred: bool,
}

/// How the interface is configured for IPv6, which every shard sends by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Configuration {
    /// The addresses this host may use, not tentative ones.
    pub addresses: Vec<Assigned>,
    /// The default routers, the first to be used.
    pub routers: Vec<Ipv6Addr>,
    /// The prefixes on the link, besides link-local addresses, whose destinations are reached directly.
    pub on_link: Vec<Prefix>,
    pub dns: Vec<Ipv6Addr>,
    /// The addresses found to be another host's, and given up, while they are remembered.
    pub duplicates: Vec<Ipv6Addr>,
    /// The hop limit and MTU to send with.
    pub hop_limit: u8,
    pub mtu: usize,
    /// Whether routers say that addresses, or other configuration, come from DHCPv6.
    pub managed: bool,
    pub other: bool,
}

impl Default for Configuration {
    fn default() -> Self {
        Self {
            addresses: Vec::new(),
            routers: Vec::new(),
            on_link: Vec::new(),
            dns: Vec::new(),
            duplicates: Vec::new(),
            hop_limit: ipv6::HOP_LIMIT,
            mtu: crate::MTU,
            managed: false,
            other: false,
        }
    }
}

impl Configuration {
    /// Whether `address` is one of this host's.
    pub fn has(&self, address: Ipv6Addr) -> bool {
        self.addresses
            .iter()
            .any(|assigned| assigned.address == address)
    }

    /// Whether `address` is reached directly, on the link: a link-local one, or one in a prefix on it.
    pub fn is_on_link(&self, address: Ipv6Addr) -> bool {
        address.is_unicast_link_local()
            || self.on_link.iter().any(|prefix| prefix.contains(address))
    }

    /// The neighbor to send to `destination` through: itself if on the link, or else the first router, if any.
    pub fn next_hop(&self, destination: Ipv6Addr) -> Option<Ipv6Addr> {
        if self.is_on_link(destination) {
            Some(destination)
        } else {
            self.routers.first().copied()
        }
    }

    /// The address to send to `destination` from (RFC 6724, section 5, in part): one of the same scope, link-local or global, preferring a preferred one, and then the one sharing the longest prefix with it.
    pub fn source(&self, destination: Ipv6Addr) -> Option<Ipv6Addr> {
        let link_local = destination.is_unicast_link_local();
        let common =
            |address: Ipv6Addr| (address.to_bits() ^ destination.to_bits()).leading_zeros();
        self.addresses
            .iter()
            .filter(|assigned| assigned.address.is_unicast_link_local() == link_local)
            .max_by_key(|assigned| (assigned.preferred, common(assigned.address)))
            .map(|assigned| assigned.address)
    }
}

/// What the client has to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transmission {
    /// A duplicate address probe for a tentative address: a neighbor solicitation for it, from the unspecified address to its solicited-node address.
    Probe(Ipv6Addr),
    /// A router solicitation to every router, from this address, or the unspecified address while the link-local address is tentative.
    RouterSolicitation(Option<Ipv6Addr>),
}

/// Where an address is in duplicate address detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Detection {
    /// Its probe is due at this time.
    Due(u64),
    /// Its probe was sent; it is tentative until this time.
    Sent(u64),
    Done,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    address: Ipv6Addr,
    prefix: Prefix,
    detection: Detection,
    /// When it stops being valid, and preferred, and whether it has been deprecated.
    valid: u64,
    preferred: u64,
    deprecated: bool,
}

impl Entry {
    /// Prefer it until `preferred`, no longer deprecated if that is after `now`. Returns whether that changes the configuration: whether an address in use was deprecated and is preferred again.
    fn prefer_until(&mut self, preferred: u64, now: u64) -> bool {
        self.preferred = preferred;
        let renewed = self.deprecated && preferred > now;
        self.deprecated &= !renewed;
        renewed && self.detection == Detection::Done
    }
}

/// Something learned from routers, until it expires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Expiring<T> {
    value: T,
    until: u64,
}

/// Add or refresh `value` in `list` until `until`, removing it if that is now; at `limit` entries a new one is ignored. Returns whether the list changed in what it holds.
fn update<T: PartialEq>(
    list: &mut Vec<Expiring<T>>,
    value: T,
    until: u64,
    now: u64,
    limit: usize,
) -> bool {
    let index = list.iter().position(|entry| entry.value == value);
    match index {
        Some(index) if until <= now => {
            list.remove(index);
            true
        }
        Some(index) => {
            list[index].until = until;
            false
        }
        None if until > now && list.len() < limit => {
            list.push(Expiring { value, until });
            true
        }
        None => false,
    }
}

/// Remove what has expired by `now` from `list`, returning whether anything was.
fn expire<T>(list: &mut Vec<Expiring<T>>, now: u64) -> bool {
    let before = list.len();
    list.retain(|entry| entry.until > now);
    list.len() != before
}

#[derive(Clone, Debug)]
pub struct Client {
    identifier: u64,
    addresses: Vec<Entry>,
    routers: Vec<Expiring<Ipv6Addr>>,
    on_link: Vec<Expiring<Prefix>>,
    dns: Vec<Expiring<Ipv6Addr>>,
    hop_limit: u8,
    mtu: usize,
    managed: bool,
    other: bool,
    /// When the next router solicitation is due, if one is, the interval after it, and how many have gone at the current interval.
    solicitation: Option<u64>,
    interval: u64,
    solicitations: u32,
    /// Whether the link-local address was found to be another's, which stops autoconfiguration.
    failed: bool,
    /// Whether routers' advertisements configure the interface, rather than an address given by hand.
    autoconfigure: bool,
    /// The addresses found to be another's, with their prefixes, not to be made again until the address's valid lifetime would have ended, as Linux forgets a failed address then (at most `ADDRESS_LIMIT`).
    duplicates: Vec<Expiring<(Prefix, Ipv6Addr)>>,
    /// The address DHCPv6 leases (`dhcpv6`), if any, and the DNS servers it names, besides routers'.
    leased: Option<Ipv6Addr>,
    leased_dns: Vec<Ipv6Addr>,
    /// Whether the configuration changed since it was last taken.
    changed: bool,
    random: u64,
}

impl Client {
    /// Start autoconfiguring the interface with link address `mac` at `now`, its first probe and solicitation delayed at random by `seed`.
    pub fn new(mac: MacAddress, seed: u64, now: u64) -> Self {
        let mut client = Self {
            identifier: identifier(mac),
            addresses: Vec::new(),
            routers: Vec::new(),
            on_link: Vec::new(),
            dns: Vec::new(),
            hop_limit: ipv6::HOP_LIMIT,
            mtu: crate::MTU,
            managed: false,
            other: false,
            solicitation: None,
            interval: SOLICITATION_INTERVAL,
            solicitations: 0,
            failed: false,
            autoconfigure: true,
            duplicates: Vec::new(),
            leased: None,
            leased_dns: Vec::new(),
            changed: false,
            random: seed,
        };
        let start = now + client.delay();
        let link_local = Prefix::LINK_LOCAL.with_identifier(client.identifier);
        client.add(link_local, Prefix::LINK_LOCAL, u64::MAX, u64::MAX, start);
        client.solicitation = Some(start);
        client
    }

    /// Configure the interface with link address `mac` by hand from `now`: with its link-local address, and `address` in `prefix`, through `router` if given, for good, each address probed for first as `new` probes, delayed at random by `seed`. Routers are neither solicited nor heeded.
    pub fn fixed(
        mac: MacAddress,
        seed: u64,
        now: u64,
        address: Ipv6Addr,
        prefix: Prefix,
        router: Option<Ipv6Addr>,
    ) -> Self {
        let mut client = Self::new(mac, seed, now);
        let start = client
            .solicitation
            .take()
            .expect("`new` solicits from the start");
        client.autoconfigure = false;
        // Unless it is the link-local address already made.
        if !client
            .addresses
            .iter()
            .any(|entry| entry.address == address)
        {
            client.add(address, prefix, u64::MAX, u64::MAX, start);
        }
        // An address of the link-local prefix is on the link already.
        if !prefix.address().is_unicast_link_local() {
            client.on_link.push(Expiring {
                value: prefix,
                until: u64::MAX,
            });
        }
        client.routers.extend(router.map(|value| Expiring {
            value,
            until: u64::MAX,
        }));
        client.changed = true;
        client
    }

    /// A random number below `bound` (SplitMix64).
    fn random(&mut self, bound: u64) -> u64 {
        self.random = self.random.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.random;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (value ^ (value >> 31)) % bound
    }

    /// A random delay of up to `START_DELAY`.
    fn delay(&mut self) -> u64 {
        self.random(START_DELAY)
    }

    /// Make `address` in `prefix`, tentative until it has been probed for from `probe`.
    fn add(&mut self, address: Ipv6Addr, prefix: Prefix, valid: u64, preferred: u64, probe: u64) {
        self.addresses.push(Entry {
            address,
            prefix,
            detection: Detection::Due(probe),
            valid,
            preferred,
            deprecated: false,
        });
    }

    /// Whether `address` is tentative: this host's once no other is found to have it.
    pub fn is_tentative(&self, address: Ipv6Addr) -> bool {
        self.addresses
            .iter()
            .any(|entry| entry.address == address && entry.detection != Detection::Done)
    }

    /// The tentative addresses, whose solicited-node groups the interface must hear to find another host with one.
    pub fn tentative(&self) -> impl Iterator<Item = Ipv6Addr> + '_ {
        self.addresses
            .iter()
            .filter(|entry| entry.detection != Detection::Done)
            .map(|entry| entry.address)
    }

    /// Whether autoconfiguration stopped, having found another host with the link-local address.
    pub fn has_failed(&self) -> bool {
        self.failed
    }

    /// Learn that another host has `address`, which is tentative: give it up, remembering it, and saying so in the configuration; and for the link-local address, every address, and stop. Returns whether it was tentative, so given up.
    pub fn conflict(&mut self, address: Ipv6Addr) -> bool {
        if !self.is_tentative(address) {
            return false;
        }
        if let Some(entry) = self.addresses.iter().find(|entry| entry.address == address)
            && self.duplicates.len() < ADDRESS_LIMIT
        {
            self.duplicates.push(Expiring {
                value: (entry.prefix, address),
                until: entry.valid,
            });
        }
        self.changed = true;
        if address.is_unicast_link_local() {
            self.failed = true;
            self.solicitation = None;
            // A global address may have been taken already, its probe having gone first.
            self.addresses.clear();
        } else {
            self.addresses.retain(|entry| entry.address != address);
        }
        true
    }

    /// Take what an advertisement from the router at `router` says, at `now`: nothing, for an interface configured by hand.
    pub fn advertise(&mut self, router: Ipv6Addr, advertisement: &RouterAdvertisement, now: u64) {
        if self.failed || !self.autoconfigure {
            return;
        }
        // A default router ends the search for one (RFC 4861, section 6.3.7); a router that is not one does not.
        if advertisement.lifetime != 0 {
            self.solicitation = None;
        }
        let lifetime = until(now, u32::from(advertisement.lifetime));
        self.changed |= update(&mut self.routers, router, lifetime, now, ROUTER_LIMIT);
        if advertisement.hop_limit != 0 && advertisement.hop_limit != self.hop_limit {
            self.hop_limit = advertisement.hop_limit;
            self.changed = true;
        }
        if let Some(mtu) = advertisement.mtu
            && let Ok(mtu) = usize::try_from(mtu)
            && (ipv6::MINIMUM_MTU..=crate::MTU).contains(&mtu)
            && mtu != self.mtu
        {
            self.mtu = mtu;
            self.changed = true;
        }
        if (advertisement.managed, advertisement.other) != (self.managed, self.other) {
            (self.managed, self.other) = (advertisement.managed, advertisement.other);
            self.changed = true;
        }
        for &(server, lifetime) in &advertisement.dns {
            let until = until(now, lifetime);
            self.changed |= update(&mut self.dns, server, until, now, SERVER_LIMIT);
        }
        expire(&mut self.duplicates, now);
        for information in &advertisement.prefixes {
            let prefix = information.prefix;
            if prefix.address().is_unicast_link_local() {
                continue;
            }
            if information.on_link {
                let until = until(now, information.valid);
                self.changed |= update(&mut self.on_link, prefix, until, now, PREFIX_LIMIT);
            }
            // Addresses come from this host's 64-bit identifier, so only from 64-bit prefixes, and lifetimes that make sense; not again where another host had this one's.
            if information.autonomous
                && prefix.length() == 64
                && information.preferred <= information.valid
                && !self
                    .duplicates
                    .iter()
                    .any(|duplicate| duplicate.value.0 == prefix)
            {
                self.autoconfigure(prefix, information.valid, information.preferred, now);
            }
        }
    }

    /// Make or update the address in `prefix`, as RFC 4862, section 5.5.3, says.
    fn autoconfigure(&mut self, prefix: Prefix, valid: u32, preferred: u32, now: u64) {
        let (valid, preferred) = (until(now, valid), until(now, preferred));
        let Some(entry) = self
            .addresses
            .iter_mut()
            .find(|entry| entry.prefix == prefix)
        else {
            let address = prefix.with_identifier(self.identifier);
            match self
                .addresses
                .iter()
                .position(|entry| entry.address == address)
            {
                // The address DHCPv6 leased, which the prefix makes too: autoconfiguration's from now on, in the prefix, for its lifetimes, so that the lease's end does not take it.
                Some(index) if valid > now => {
                    let entry = &mut self.addresses[index];
                    entry.prefix = prefix;
                    entry.valid = valid;
                    let renewed = entry.prefer_until(preferred, now);
                    self.changed |= renewed || entry.detection == Detection::Done;
                    self.leased = None;
                }
                None if valid > now && self.addresses.len() < ADDRESS_LIMIT => {
                    self.add(address, prefix, valid, preferred, now);
                }
                _ => {}
            }
            return;
        };
        self.changed |= entry.prefer_until(preferred, now);
        // An advertisement may lengthen an address's life, or shorten it to no less than two hours, so that a forged one cannot end it.
        let remaining = entry.valid.saturating_sub(now);
        if valid.saturating_sub(now) > TWO_HOURS || valid > entry.valid {
            entry.valid = valid;
        } else if remaining > TWO_HOURS {
            entry.valid = now + TWO_HOURS;
        }
    }

    /// Whether routers' advertisements configure the interface, so that DHCPv6 may, as they say.
    pub fn autoconfigures(&self) -> bool {
        self.autoconfigure && !self.failed
    }

    /// Use what DHCPv6 leases at `now` (`dhcpv6::Lease`), or, with none, no longer: its address, a /128, since DHCPv6 says nothing of prefixes, which is probed for first as autoconfigured ones are, and kept for its lifetimes; and its DNS servers, after routers'.
    pub fn lease(&mut self, lease: Option<&crate::dhcpv6::Lease>, now: u64) {
        let leased = lease.and_then(|lease| lease.address);
        // Another address, or none: the one leased before goes.
        if let Some(previous) = self.leased
            && leased.is_none_or(|leased| leased.address != previous)
        {
            // A change, unless it was still tentative, or gone already, as another's.
            self.changed |= self
                .addresses
                .iter()
                .any(|entry| entry.address == previous && entry.detection == Detection::Done);
            self.addresses.retain(|entry| entry.address != previous);
            self.leased = None;
        }
        if let Some(leased) = leased {
            let (valid, preferred) = (until(now, leased.valid), until(now, leased.preferred));
            let found = self
                .addresses
                .iter()
                .position(|entry| entry.address == leased.address);
            // An address autoconfigured, or the link-local one, is not DHCPv6's to change or take away: a lease of it is refused.
            match found {
                Some(index) if self.leased == Some(leased.address) => {
                    let entry = &mut self.addresses[index];
                    entry.valid = valid;
                    self.changed |= entry.prefer_until(preferred, now);
                }
                Some(_) => {}
                None if self.addresses.len() < ADDRESS_LIMIT => {
                    let prefix = Prefix::new(leased.address, 128);
                    self.add(leased.address, prefix, valid, preferred, now);
                    self.leased = Some(leased.address);
                }
                None => {}
            }
        }
        let dns = lease.map_or_else(Vec::new, |lease| lease.dns.clone());
        if dns != self.leased_dns {
            self.leased_dns = dns;
            self.changed = true;
        }
    }

    /// Do what is due at `now`, adding what to send to `transmissions`.
    pub fn poll(&mut self, now: u64, transmissions: &mut Vec<Transmission>) {
        let mut changed = false;
        self.addresses.retain_mut(|entry| {
            if entry.valid <= now {
                changed |= entry.detection == Detection::Done;
                return false;
            }
            match entry.detection {
                Detection::Due(at) if at <= now => {
                    transmissions.push(Transmission::Probe(entry.address));
                    entry.detection = Detection::Sent(now + PROBE_WAIT);
                }
                Detection::Sent(at) if at <= now => {
                    entry.detection = Detection::Done;
                    changed = true;
                }
                _ => {}
            }
            if !entry.deprecated && entry.preferred <= now {
                entry.deprecated = true;
                changed |= entry.detection == Detection::Done;
            }
            true
        });
        changed |= expire(&mut self.on_link, now) | expire(&mut self.dns, now);
        if expire(&mut self.routers, now) {
            changed = true;
            if self.routers.is_empty() && !self.failed {
                // Lost every router: look for one again.
                self.solicitation = Some(now);
                (self.interval, self.solicitations) = (SOLICITATION_INTERVAL, 0);
            }
        }
        self.changed |= changed;
        if let Some(at) = self.solicitation
            && at <= now
        {
            let link_local = self
                .addresses
                .iter()
                .find(|entry| {
                    entry.address.is_unicast_link_local() && entry.detection == Detection::Done
                })
                .map(|entry| entry.address);
            transmissions.push(Transmission::RouterSolicitation(link_local));
            self.solicitations += 1;
            if self.solicitations > SOLICITATIONS {
                self.interval = (self.interval * 2).min(SOLICITATION_LIMIT);
            }
            // Within a tenth either way, so that hosts that started together do not keep soliciting together (RFC 7559, section 2).
            let jitter = self.random(self.interval / 5);
            self.solicitation = Some(now + self.interval - self.interval / 10 + jitter);
        }
    }

    /// When `poll` next has work.
    pub fn next_deadline(&self) -> u64 {
        let addresses = self.addresses.iter().flat_map(|entry| {
            let detection = match entry.detection {
                Detection::Due(at) | Detection::Sent(at) => at,
                Detection::Done => u64::MAX,
            };
            let preferred = if entry.deprecated {
                u64::MAX
            } else {
                entry.preferred
            };
            [detection, preferred, entry.valid]
        });
        let learned = self
            .routers
            .iter()
            .map(|router| router.until)
            .chain(self.on_link.iter().map(|prefix| prefix.until))
            .chain(self.dns.iter().map(|server| server.until));
        addresses
            .chain(learned)
            .chain(self.solicitation)
            .min()
            .unwrap_or(u64::MAX)
    }

    /// The configuration as it is, if it changed since it was last taken.
    pub fn take_change(&mut self) -> Option<Configuration> {
        if !core::mem::take(&mut self.changed) {
            return None;
        }
        Some(Configuration {
            addresses: self
                .addresses
                .iter()
                .filter(|entry| entry.detection == Detection::Done)
                .map(|entry| Assigned {
                    address: entry.address,
                    prefix: entry.prefix,
                    preferred: !entry.deprecated,
                })
                .collect(),
            routers: self.routers.iter().map(|router| router.value).collect(),
            on_link: self.on_link.iter().map(|prefix| prefix.value).collect(),
            // Routers', then DHCPv6's, each once.
            dns: self
                .dns
                .iter()
                .map(|server| server.value)
                .chain(
                    self.leased_dns
                        .iter()
                        .copied()
                        .filter(|server| !self.dns.iter().any(|known| known.value == *server)),
                )
                .collect(),
            duplicates: self
                .duplicates
                .iter()
                .map(|duplicate| duplicate.value.1)
                .collect(),
            hop_limit: self.hop_limit,
            mtu: self.mtu,
            managed: self.managed,
            other: self.other,
        })
    }
}

#[cfg(test)]
mod tests;
