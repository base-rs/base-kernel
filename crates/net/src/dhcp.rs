// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A DHCP client for IPv4 (RFC 2131, with the options of RFC 2132).
//!
//! The client does no I/O: `transmission` gives the message it has to send now, if any, with where to send it; `receive` takes a message from a server; and `poll` runs the lease's timers, which `next_deadline` reports. Each returns an `Event` when the interface's configuration changes. Times are nanoseconds.
//!
//! It asks for the broadcast flag, so that servers answer an address-less client by broadcast. It does not probe an offered address with ARP before using it, nor read options from the `sname` and `file` fields (option 52).

use crate::ethernet::MacAddress;
use crate::ipv4::{Address, Cidr};
use alloc::vec::Vec;

pub const CLIENT_PORT: u16 = 68;
pub const SERVER_PORT: u16 = 67;

/// The fields before the options, and the magic cookie that starts them.
const FIXED_LENGTH: usize = 236;
const MAGIC: [u8; 4] = [99, 130, 83, 99];
/// The shortest message sent, as BOOTP relays expect (RFC 1542, section 2.1).
const MINIMUM_LENGTH: usize = 300;
const BOOT_REQUEST: u8 = 1;
const BOOT_REPLY: u8 = 2;
/// Hardware type Ethernet, with 6-byte addresses.
const ETHERNET: u8 = 1;
const FLAG_BROADCAST: u16 = 0x8000;

const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;

const OPTION_PAD: u8 = 0;
const OPTION_SUBNET_MASK: u8 = 1;
const OPTION_ROUTER: u8 = 3;
const OPTION_DNS: u8 = 6;
const OPTION_MTU: u8 = 26;
const OPTION_REQUESTED_ADDRESS: u8 = 50;
const OPTION_LEASE_TIME: u8 = 51;
const OPTION_MESSAGE_TYPE: u8 = 53;
const OPTION_SERVER: u8 = 54;
const OPTION_PARAMETERS: u8 = 55;
const OPTION_MAXIMUM_SIZE: u8 = 57;
const OPTION_RENEWAL_TIME: u8 = 58;
const OPTION_REBINDING_TIME: u8 = 59;
const OPTION_CLIENT_IDENTIFIER: u8 = 61;
const OPTION_END: u8 = 255;

/// A lease that never expires.
const INFINITE: u32 = u32::MAX;
/// The most DNS servers kept from a lease.
pub const DNS_LIMIT: usize = 3;

const SECOND: u64 = 1_000_000_000;
/// Retransmission while acquiring a lease: from 4 s, doubling up to 64 s, each randomized by up to a second either way (RFC 2131, section 4.1).
const FIRST_RETRY: u64 = 4 * SECOND;
const LAST_RETRY: u64 = 64 * SECOND;
/// Requests for an offered address before starting over.
const REQUEST_ATTEMPTS: u32 = 4;
/// The shortest wait between requests to renew or rebind (RFC 2131, section 4.4.5).
const RENEWAL_RETRY: u64 = 60 * SECOND;
/// The shortest lease used, so that a server granting none or a few seconds cannot keep the client cycling without backoff.
pub const MINIMUM_LEASE: u32 = 60;

/// An interface's configuration from a lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub address: Cidr,
    pub router: Option<Address>,
    pub dns: Vec<Address>,
    /// The interface's MTU (option 26), as clouds give theirs, such as GCP's 1460: from 576 (`MINIMUM_MTU`) to the stack's, 1500, which a larger one is held to.
    pub mtu: Option<u16>,
    /// The server that granted it, and for how long, in seconds (`u32::MAX` for ever).
    pub server: Address,
    pub seconds: u32,
}

/// A change to the interface's configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Use this lease's configuration: a new one, or one renewed or rebound, perhaps with changes.
    Configured(Lease),
    /// The lease ended without renewal, or a server refused it: stop using its address.
    Lost,
}

/// A message to send, from `source` to `destination`, both on the DHCP ports: broadcast while the client has no address or is rebinding, and to the server while it renews.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transmission {
    pub source: Address,
    pub destination: Address,
    pub payload: Vec<u8>,
}

/// A server's reply, as far as the client needs it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Reply {
    kind: u8,
    transaction: u32,
    your_address: Address,
    client_mac: MacAddress,
    server: Option<Address>,
    mask: Option<Address>,
    router: Option<Address>,
    dns: Vec<Address>,
    mtu: Option<u16>,
    lease: Option<u32>,
    renewal: Option<u32>,
    rebinding: Option<u32>,
}

impl Reply {
    fn parse(message: &[u8]) -> Option<Self> {
        let fixed = message.get(..FIXED_LENGTH + MAGIC.len())?;
        if fixed[0] != BOOT_REPLY
            || fixed[1] != ETHERNET
            || fixed[2] != 6
            || fixed[FIXED_LENGTH..] != MAGIC
        {
            return None;
        }
        let address = |offset: usize| Address(crate::field(fixed, offset));
        let mut reply = Reply {
            transaction: u32::from_be_bytes(crate::field(fixed, 4)),
            your_address: address(16),
            client_mac: MacAddress(crate::field(fixed, 28)),
            ..Reply::default()
        };
        let mut options = &message[FIXED_LENGTH + MAGIC.len()..];
        while let [code, rest @ ..] = options {
            match *code {
                OPTION_PAD => {
                    options = rest;
                    continue;
                }
                OPTION_END => break,
                _ => {}
            }
            let (&length, rest) = rest.split_first()?;
            let (value, rest) = rest.split_at_checked(usize::from(length))?;
            options = rest;
            let first = || value.first_chunk::<4>().map(|&octets| Address(octets));
            let seconds = || {
                value
                    .first_chunk::<4>()
                    .map(|&octets| u32::from_be_bytes(octets))
            };
            match *code {
                OPTION_MESSAGE_TYPE => reply.kind = value.first().copied().unwrap_or(0),
                OPTION_SERVER => reply.server = first(),
                OPTION_SUBNET_MASK => reply.mask = first(),
                OPTION_ROUTER => reply.router = first(),
                OPTION_DNS => {
                    reply.dns = value
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|&octets| Address(octets))
                        .take(DNS_LIMIT)
                        .collect();
                }
                OPTION_MTU => {
                    reply.mtu = value
                        .first_chunk::<2>()
                        .map(|&octets| u16::from_be_bytes(octets))
                }
                OPTION_LEASE_TIME => reply.lease = seconds(),
                OPTION_RENEWAL_TIME => reply.renewal = seconds(),
                OPTION_REBINDING_TIME => reply.rebinding = seconds(),
                _ => {}
            }
        }
        (reply.kind != 0).then_some(reply)
    }

    /// The lease this reply grants, if its address is usable, from its server, or `server` if it names none.
    fn lease(&self, server: Address) -> Option<Lease> {
        let server = self.server.unwrap_or(server);
        if !self.your_address.is_routable() {
            return None;
        }
        Some(Lease {
            address: Cidr {
                address: self.your_address,
                prefix: self
                    .mask
                    .and_then(prefix)
                    .unwrap_or_else(|| classful(self.your_address)),
            },
            router: self.router.filter(Address::is_routable),
            dns: self
                .dns
                .iter()
                .copied()
                .filter(Address::is_routable)
                .collect(),
            mtu: self
                .mtu
                .filter(|&mtu| mtu >= MINIMUM_MTU)
                .map(|mtu| mtu.min(crate::MTU as u16)),
            server,
            seconds: self.lease.unwrap_or(INFINITE).max(MINIMUM_LEASE),
        })
    }
}

/// The least MTU an option may set: IPv4's least datagram every host takes (RFC 791), as dhcpcd holds it; IPv4's least MTU, 68, would leave TCP's acknowledgments with options no room.
const MINIMUM_MTU: u16 = 576;

/// A subnet mask's prefix length, if its ones are contiguous.
fn prefix(mask: Address) -> Option<u8> {
    let bits = u32::from_be_bytes(mask.0);
    let ones = bits.leading_ones();
    (bits.checked_shl(ones).unwrap_or(0) == 0).then_some(ones as u8)
}

/// The prefix of an address's class, for a server that sends no subnet mask (RFC 2131 asks for one).
fn classful(address: Address) -> u8 {
    match address.0[0] {
        0..=127 => 8,
        128..=191 => 16,
        _ => 24,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    /// Broadcasting discovers, waiting for an offer.
    Selecting,
    /// Broadcasting requests for an offered address, waiting for its acknowledgment.
    Requesting {
        offer: Lease,
        attempts: u32,
    },
    /// Holding a lease, renewing it at T1 from the server that granted it, and from any at T2.
    Bound,
    Renewing,
    Rebinding,
}

#[derive(Debug)]
pub struct Client {
    mac: MacAddress,
    state: State,
    lease: Option<Lease>,
    /// When the lease was granted, and when it is to be renewed, rebound and given up.
    renew_at: u64,
    rebind_at: u64,
    expires_at: u64,
    /// When the client next sends, and how long it waited last, while acquiring a lease.
    send_at: Option<u64>,
    retry: u64,
    /// The transaction, and when it started, for the `secs` field.
    transaction: u32,
    started: u64,
    random: u64,
}

impl Client {
    /// A client for the interface with `mac`, which starts discovering at `now`; `seed` makes its transactions and timing unpredictable.
    pub fn new(mac: MacAddress, seed: u64, now: u64) -> Self {
        let mut client = Self {
            mac,
            state: State::Selecting,
            lease: None,
            renew_at: u64::MAX,
            rebind_at: u64::MAX,
            expires_at: u64::MAX,
            send_at: None,
            retry: 0,
            transaction: 0,
            started: now,
            // Never zero, which xorshift would keep.
            random: seed | 1,
        };
        client.start_over(now);
        client
    }

    /// The lease in use, if any.
    pub fn lease(&self) -> Option<&Lease> {
        self.lease.as_ref()
    }

    /// When `poll` or `transmission` next has work: `u64::MAX` for never, as for a lease that does not expire.
    pub fn next_deadline(&self) -> u64 {
        let timer = match self.state {
            State::Bound => self.renew_at,
            State::Renewing => self.rebind_at,
            State::Rebinding => self.expires_at,
            State::Selecting | State::Requesting { .. } => u64::MAX,
        };
        timer.min(self.send_at.unwrap_or(u64::MAX))
    }

    /// Run the lease's timers due at `now`: renewing at T1, rebinding at T2, and giving the lease up when it expires.
    pub fn poll(&mut self, now: u64) -> Option<Event> {
        if matches!(self.state, State::Rebinding) && now >= self.expires_at {
            self.lease = None;
            self.start_over(now);
            return Some(Event::Lost);
        }
        if matches!(self.state, State::Renewing) && now >= self.rebind_at {
            self.state = State::Rebinding;
            self.send_at = Some(now);
        }
        if matches!(self.state, State::Bound) && now >= self.renew_at {
            self.state = State::Renewing;
            self.transaction = self.next_random() as u32;
            self.started = now;
            self.send_at = Some(now);
        }
        None
    }

    /// The message to send at `now`, if one is due, scheduling the next.
    pub fn transmission(&mut self, now: u64) -> Option<Transmission> {
        if self.send_at.is_none_or(|at| now < at) {
            return None;
        }
        let unspecified = Address([0; 4]);
        let (kind, source, destination, requested, server) = match &self.state {
            State::Selecting => (DISCOVER, unspecified, Address::BROADCAST, None, None),
            State::Requesting { offer, .. } => (
                REQUEST,
                unspecified,
                Address::BROADCAST,
                Some(offer.address.address),
                Some(offer.server),
            ),
            State::Renewing | State::Rebinding => {
                let lease = self.lease.as_ref().expect("renewing or rebinding a lease");
                let destination = if self.state == State::Renewing {
                    lease.server
                } else {
                    Address::BROADCAST
                };
                (REQUEST, lease.address.address, destination, None, None)
            }
            State::Bound => unreachable!("a bound client sends nothing until it renews"),
        };
        self.send_at = Some(match self.state {
            State::Selecting | State::Requesting { .. } => {
                self.retry = (self.retry * 2).clamp(FIRST_RETRY, LAST_RETRY);
                let jitter = self.next_random() % (2 * SECOND);
                now + self.retry - SECOND + jitter
            }
            // Half the time left until the next stage, but not less than a minute.
            State::Renewing => now + (self.rebind_at.saturating_sub(now) / 2).max(RENEWAL_RETRY),
            _ => now + (self.expires_at.saturating_sub(now) / 2).max(RENEWAL_RETRY),
        });
        if let State::Requesting { attempts, .. } = &mut self.state {
            *attempts += 1;
            if *attempts > REQUEST_ATTEMPTS {
                self.start_over(now);
                return self.transmission(now);
            }
        }
        let elapsed = (now.saturating_sub(self.started) / SECOND).min(u64::from(u16::MAX)) as u16;
        Some(Transmission {
            source,
            destination,
            payload: self.message(kind, elapsed, source, requested, server),
        })
    }

    /// Take a message from a server, received at `now`.
    pub fn receive(&mut self, message: &[u8], now: u64) -> Option<Event> {
        let reply = Reply::parse(message)?;
        if reply.transaction != self.transaction || reply.client_mac != self.mac {
            return None;
        }
        match (&self.state, reply.kind) {
            // An offer must say which server it is from, for the request to name.
            (State::Selecting, OFFER) => {
                let offer = reply.lease(reply.server?)?;
                self.state = State::Requesting { offer, attempts: 0 };
                self.retry = 0;
                self.send_at = Some(now);
                None
            }
            (State::Requesting { offer, .. }, ACK)
                if reply.server.is_none_or(|server| server == offer.server) =>
            {
                let lease = reply.lease(offer.server)?;
                self.bind(lease, &reply, now)
            }
            (State::Renewing | State::Rebinding, ACK) => {
                let server = self.lease.as_ref().expect("renewing a lease").server;
                let lease = reply.lease(server)?;
                self.bind(lease, &reply, now)
            }
            (State::Requesting { offer, .. }, NAK)
                if reply.server.is_none_or(|server| server == offer.server) =>
            {
                self.start_over(now);
                None
            }
            (State::Renewing | State::Rebinding, NAK) => {
                self.lease = None;
                self.start_over(now);
                Some(Event::Lost)
            }
            _ => None,
        }
    }

    /// Use `lease`, granted at `now` by `reply`, which may set its renewal and rebinding times.
    fn bind(&mut self, lease: Lease, reply: &Reply, now: u64) -> Option<Event> {
        self.state = State::Bound;
        self.send_at = None;
        self.set_timers(lease.seconds, reply.renewal, reply.rebinding, now);
        self.lease = Some(lease.clone());
        Some(Event::Configured(lease))
    }

    /// Set T1, T2 and the expiry from a lease of `seconds` granted at `now`: T1 and T2 at half and seven eighths of it unless the server says otherwise, in order, and not before half the shortest lease, so that a server's zero cannot keep the client renewing without backoff.
    fn set_timers(&mut self, seconds: u32, renewal: Option<u32>, rebinding: Option<u32>, now: u64) {
        if seconds == INFINITE {
            (self.renew_at, self.rebind_at, self.expires_at) = (u64::MAX, u64::MAX, u64::MAX);
            return;
        }
        let at = |seconds: u64| now.saturating_add(seconds * SECOND);
        let lease = u64::from(seconds);
        let earliest = u64::from(MINIMUM_LEASE / 2);
        let rebind = rebinding
            .map_or(lease * 7 / 8, u64::from)
            .clamp(earliest, lease);
        let renew = renewal.map_or(lease / 2, u64::from).clamp(earliest, rebind);
        (self.renew_at, self.rebind_at, self.expires_at) = (at(renew), at(rebind), at(lease));
    }

    /// Discover afresh, in a new transaction, sending at `now`.
    fn start_over(&mut self, now: u64) {
        self.state = State::Selecting;
        self.transaction = self.next_random() as u32;
        self.started = now;
        self.retry = 0;
        self.send_at = Some(now);
    }

    /// Xorshift: unpredictable enough for transactions and jitter, given a random seed.
    fn next_random(&mut self) -> u64 {
        let mut x = self.random;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.random = x;
        x
    }

    fn message(
        &self,
        kind: u8,
        elapsed: u16,
        client_address: Address,
        requested: Option<Address>,
        server: Option<Address>,
    ) -> Vec<u8> {
        let mut message = alloc::vec![0; FIXED_LENGTH];
        message[0] = BOOT_REQUEST;
        message[1] = ETHERNET;
        message[2] = 6;
        message[4..8].copy_from_slice(&self.transaction.to_be_bytes());
        message[8..10].copy_from_slice(&elapsed.to_be_bytes());
        // Broadcast replies while the client cannot receive unicast to an address it does not have.
        if client_address == Address([0; 4]) {
            message[10..12].copy_from_slice(&FLAG_BROADCAST.to_be_bytes());
        }
        message[12..16].copy_from_slice(&client_address.0);
        message[28..34].copy_from_slice(&self.mac.0);
        message.extend_from_slice(&MAGIC);
        message.extend_from_slice(&[OPTION_MESSAGE_TYPE, 1, kind]);
        message.extend_from_slice(&[OPTION_CLIENT_IDENTIFIER, 7, ETHERNET]);
        message.extend_from_slice(&self.mac.0);
        if let Some(requested) = requested {
            message.extend_from_slice(&[OPTION_REQUESTED_ADDRESS, 4]);
            message.extend_from_slice(&requested.0);
        }
        if let Some(server) = server {
            message.extend_from_slice(&[OPTION_SERVER, 4]);
            message.extend_from_slice(&server.0);
        }
        // Room for a reply in an unfragmented packet of the interface's MTU.
        let maximum =
            (crate::MTU - crate::ipv4::MINIMUM_HEADER_LENGTH - crate::udp::HEADER_LENGTH) as u16;
        message.extend_from_slice(&[OPTION_MAXIMUM_SIZE, 2]);
        message.extend_from_slice(&maximum.to_be_bytes());
        message.extend_from_slice(&[
            OPTION_PARAMETERS,
            7,
            OPTION_SUBNET_MASK,
            OPTION_ROUTER,
            OPTION_DNS,
            OPTION_MTU,
            OPTION_LEASE_TIME,
            OPTION_RENEWAL_TIME,
            OPTION_REBINDING_TIME,
            OPTION_END,
        ]);
        message.resize(message.len().max(MINIMUM_LENGTH), OPTION_PAD);
        message
    }
}

#[cfg(test)]
mod tests;
