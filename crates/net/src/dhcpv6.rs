// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A DHCPv6 client (RFC 8415): an address for the interface, by an identity association for a non-temporary address (IA_NA), with the DNS servers that servers name (RFC 3646), when routers say addresses come from DHCPv6, as GCP's and AWS's do; or DNS servers alone, by Information-Request, when they say only other configuration does.
//!
//! The client does no I/O, as `dhcp`'s: `transmission` gives the message it has to send now, if any, always to the servers' and relays' group (`SERVERS`) on the link, from the link-local address; `receive` takes a server's message; and `poll` runs the lease's timers, which `next_deadline` reports. Each returns an `Event` when the configuration changes. Times are nanoseconds.
//!
//! Its messages are retransmitted as section 15 says, each timeout about double the last, within a tenth either way at random, up to the message's maximum, which servers may set for Solicits and Information-Requests (`SOL_MAX_RT`, `INF_MAX_RT`). It identifies itself by its link address (DUID-LL). A lease is kept through a server's failure to renew it, until it expires or a server says it is no longer valid; a server that has no binding for it is asked for it again (section 18.2.10.1). An address found to be another host's is declined to its server (section 18.2.8), and not taken again. Not yet, or not at all: it takes the first Advertise that offers an address rather than gathering them for the first timeout (section 18.2.1), and so ignores servers' preferences; and it uses neither Rapid Commit, a server's unicast address, Reconfigure, nor Release.

use crate::ethernet::MacAddress;
use alloc::vec::Vec;
use core::net::Ipv6Addr;

pub const CLIENT_PORT: u16 = 546;
pub const SERVER_PORT: u16 = 547;
/// All_DHCP_Relay_Agents_and_Servers, on the link (RFC 8415, section 7.1).
pub const SERVERS: Ipv6Addr = Ipv6Addr::new(0xFF02, 0, 0, 0, 0, 0, 1, 2);

const SOLICIT: u8 = 1;
const ADVERTISE: u8 = 2;
const REQUEST: u8 = 3;
const RENEW: u8 = 5;
const REBIND: u8 = 6;
const REPLY: u8 = 7;
const DECLINE: u8 = 9;
const INFORMATION_REQUEST: u8 = 11;

const OPTION_CLIENT: u16 = 1;
const OPTION_SERVER: u16 = 2;
const OPTION_IA_NA: u16 = 3;
const OPTION_ADDRESS: u16 = 5;
const OPTION_REQUESTED: u16 = 6;
const OPTION_ELAPSED: u16 = 8;
const OPTION_STATUS: u16 = 13;
const OPTION_DNS: u16 = 23;
const OPTION_REFRESH: u16 = 32;
const OPTION_SOLICIT_MAXIMUM: u16 = 82;
const OPTION_INFORMATION_MAXIMUM: u16 = 83;

/// The status codes the client tells apart (section 21.13): success, and a server having no binding for the client's lease.
const SUCCESS: u16 = 0;
const NO_BINDING: u16 = 3;

const SECOND: u64 = 1_000_000_000;
/// A lifetime that never ends.
const INFINITE: u32 = u32::MAX;
/// The identity association's own identifier: the interface has one.
const IAID: u32 = 1;
/// The most DNS servers taken, and addresses remembered as declined.
const DNS_LIMIT: usize = 4;
const DECLINED_LIMIT: usize = 4;

/// The timeouts of section 7.6: each message's initial and greatest, and the most times a Request is sent.
const SOLICIT_DELAY: u64 = SECOND;
const SOLICIT_TIMEOUT: u64 = SECOND;
const SOLICIT_MAXIMUM: u64 = 3_600 * SECOND;
const REQUEST_TIMEOUT: u64 = SECOND;
const REQUEST_MAXIMUM: u64 = 30 * SECOND;
const REQUEST_ATTEMPTS: u32 = 10;
const DECLINE_TIMEOUT: u64 = SECOND;
const DECLINE_ATTEMPTS: u32 = 5;
const RENEW_TIMEOUT: u64 = 10 * SECOND;
const RENEW_MAXIMUM: u64 = 600 * SECOND;
const INFORMATION_TIMEOUT: u64 = SECOND;
const INFORMATION_MAXIMUM: u64 = 3_600 * SECOND;
/// How long DNS servers from an Information-Request are used before asking again, unless the server says (section 21.23), and the least it may say.
const REFRESH_DEFAULT: u32 = 86_400;
const REFRESH_MINIMUM: u32 = 600;
/// The range in which a server's `SOL_MAX_RT` or `INF_MAX_RT` is taken, in seconds (sections 21.24 and 21.25).
const MAXIMUM_RANGE: core::ops::RangeInclusive<u32> = 60..=86_400;
/// The least T1 the client chooses itself, in seconds, so that a lease with no preferred lifetime is not renewed as fast as a server answers.
const RENEWAL_MINIMUM: u32 = 1;

/// An address leased, and for how long, in seconds, it is preferred and valid (`u32::MAX` for ever).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Leased {
    pub address: Ipv6Addr,
    pub preferred: u32,
    pub valid: u32,
}

/// What a server configured: an address, unless it was asked only for other configuration, and DNS servers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub address: Option<Leased>,
    pub dns: Vec<Ipv6Addr>,
}

/// A change to the interface's configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Use this configuration: new, renewed or rebound, perhaps changed.
    Configured(Lease),
    /// The address's lease ended, or the server no longer has it: stop using it.
    Lost,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Soliciting,
    /// Asking `server` for `address`: as it advertised, or again, holding it, when a server had no binding for it.
    Requesting {
        server: Vec<u8>,
        address: Ipv6Addr,
        attempts: u32,
    },
    Bound,
    Renewing,
    Rebinding,
    /// Telling `server` that `address` is another host's.
    Declining {
        server: Vec<u8>,
        address: Ipv6Addr,
        attempts: u32,
    },
    /// Asking for other configuration alone; and holding it until it is to be refreshed.
    Informing,
    Informed,
}

/// An identity association, as a server's message holds it: its status, T1 and T2, and the addresses whose lifetimes make sense (section 21.6).
#[derive(Debug)]
struct Association {
    status: u16,
    renewal: u32,
    rebinding: u32,
    addresses: Vec<Leased>,
}

/// A server's message, as far as the client reads it.
#[derive(Debug, Default)]
struct Message {
    kind: u8,
    transaction: u32,
    client: Option<Vec<u8>>,
    server: Option<Vec<u8>>,
    status: u16,
    association: Option<Association>,
    dns: Vec<Ipv6Addr>,
    refresh: Option<u32>,
    solicit_maximum: Option<u32>,
    information_maximum: Option<u32>,
}

/// Each option in `bytes`, its code and its data; `None` if one runs past the end.
fn options(bytes: &[u8]) -> Option<Vec<(u16, &[u8])>> {
    let mut found = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let header = rest.first_chunk::<4>()?;
        let code = u16::from_be_bytes([header[0], header[1]]);
        let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
        let data = rest.get(4..4 + length)?;
        found.push((code, data));
        rest = &rest[4 + length..];
    }
    Some(found)
}

/// A status option's code: success for an empty one.
fn status(data: &[u8]) -> u16 {
    data.first_chunk::<2>()
        .map_or(SUCCESS, |&code| u16::from_be_bytes(code))
}

/// Whether `address` is one a server may lease, or name as a DNS server: a unicast address of global or unique local scope, not unspecified, loopback, multicast, link-local, or IPv4-mapped, which a server leasing would make this host lose its own, or answer as an IPv4 host.
fn usable(address: Ipv6Addr) -> bool {
    !(address.is_unspecified()
        || address.is_loopback()
        || address.is_multicast()
        || address.is_unicast_link_local()
        || address.to_ipv4_mapped().is_some())
}

/// The big-endian `u32` at `offset` in `data`, if it holds one there.
fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    data.get(offset..offset + 4)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_be_bytes)
}

/// The big-endian `u32` at `offset` in `bytes`, which holds one there.
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32_at(bytes, offset).expect("within the fixed part")
}

impl Message {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let (&kind, rest) = bytes.split_first()?;
        let transaction = rest.first_chunk::<3>()?;
        let mut message = Message {
            kind,
            transaction: u32::from_be_bytes([0, transaction[0], transaction[1], transaction[2]]),
            ..Message::default()
        };
        for (code, data) in options(&rest[3..])? {
            match code {
                OPTION_CLIENT => message.client = Some(data.to_vec()),
                OPTION_SERVER => message.server = Some(data.to_vec()),
                OPTION_STATUS => message.status = status(data),
                // The first that makes sense: one whose T1 is after its T2, both set, is discarded, as if the server had not sent it (section 21.4).
                OPTION_IA_NA if message.association.is_none() && u32_at(data, 0) == Some(IAID) => {
                    let association = Self::association(data)?;
                    message.association = (association.rebinding == 0
                        || association.renewal <= association.rebinding)
                        .then_some(association);
                }
                OPTION_DNS => {
                    message.dns = data
                        .as_chunks::<16>()
                        .0
                        .iter()
                        .map(|&octets| Ipv6Addr::from(octets))
                        // Ones this host can reach without a scope, so not link-local.
                        .filter(|&address| usable(address))
                        .take(DNS_LIMIT)
                        .collect();
                }
                OPTION_REFRESH => message.refresh = u32_at(data, 0),
                OPTION_SOLICIT_MAXIMUM => message.solicit_maximum = u32_at(data, 0),
                OPTION_INFORMATION_MAXIMUM => message.information_maximum = u32_at(data, 0),
                _ => {}
            }
        }
        Some(message)
    }

    /// An IA_NA's status, T1, T2, and its addresses whose preferred lifetimes are no longer than their valid ones, and whose own status does not withhold them.
    fn association(data: &[u8]) -> Option<Association> {
        let (fixed, inner) = data.split_first_chunk::<12>()?;
        let mut association = Association {
            status: SUCCESS,
            renewal: word(fixed, 4),
            rebinding: word(fixed, 8),
            addresses: Vec::new(),
        };
        for (option, value) in options(inner)? {
            if option == OPTION_STATUS {
                association.status = status(value);
            } else if option == OPTION_ADDRESS {
                let (address, inner) = value.split_first_chunk::<24>()?;
                let (preferred, valid) = (word(address, 16), word(address, 20));
                // Of an address's own options, only a failing status matters, which withholds it.
                let failed = options(inner)?
                    .iter()
                    .any(|&(option, value)| option == OPTION_STATUS && status(value) != SUCCESS);
                if preferred <= valid && !failed {
                    let octets: [u8; 16] = address[..16].try_into().expect("16 bytes");
                    association.addresses.push(Leased {
                        address: Ipv6Addr::from(octets),
                        preferred,
                        valid,
                    });
                }
            }
        }
        Some(association)
    }

    /// The address it leases, if it is a success that leases one still valid, of a kind a server may lease (`usable`), and not among `declined`.
    fn leased(&self, declined: &[Ipv6Addr]) -> Option<Leased> {
        let association = self.association.as_ref()?;
        if self.status != SUCCESS || association.status != SUCCESS {
            return None;
        }
        association.addresses.iter().copied().find(|leased| {
            leased.valid > 0 && usable(leased.address) && !declined.contains(&leased.address)
        })
    }
}

#[derive(Clone, Debug)]
pub struct Client {
    /// The client's identifier, DUID-LL: type 3, Ethernet, and the link address.
    duid: [u8; 10],
    /// Whether it asks for an address, or only for other configuration.
    addresses: bool,
    state: State,
    /// The server leasing the address, and the lease.
    server: Vec<u8>,
    lease: Option<Lease>,
    /// When the lease is to be renewed, rebound, and given up, or other configuration refreshed.
    renew_at: u64,
    rebind_at: u64,
    expires_at: u64,
    /// When the client next sends, the timeout after that, and the transaction and when its exchange began, for the elapsed time.
    send_at: Option<u64>,
    timeout: u64,
    transaction: u32,
    started: u64,
    /// The greatest timeouts of Solicits and Information-Requests, which servers may set.
    solicit_maximum: u64,
    information_maximum: u64,
    /// The addresses declined as other hosts', not to be taken again, the most recent last.
    declined: Vec<Ipv6Addr>,
    random: u64,
}

impl Client {
    /// A client for the interface with `mac` which, from `now`, asks for an address, or, unless `addresses`, only for other configuration; `seed` makes its transactions and timing unpredictable.
    pub fn new(mac: MacAddress, addresses: bool, seed: u64, now: u64) -> Self {
        let [a, b, c, d, e, f] = mac.0;
        let mut client = Self {
            duid: [0, 3, 0, 1, a, b, c, d, e, f],
            addresses,
            state: if addresses {
                State::Soliciting
            } else {
                State::Informing
            },
            server: Vec::new(),
            lease: None,
            renew_at: u64::MAX,
            rebind_at: u64::MAX,
            expires_at: u64::MAX,
            send_at: None,
            timeout: 0,
            transaction: 0,
            started: now,
            solicit_maximum: SOLICIT_MAXIMUM,
            information_maximum: INFORMATION_MAXIMUM,
            declined: Vec::new(),
            random: seed,
        };
        // The first message waits up to a second, so that hosts starting together do not ask together (sections 18.2.1 and 18.2.6).
        let delay = client.next_random() % (SOLICIT_DELAY + 1);
        client.begin(now + delay);
        client
    }

    /// Whether it asks for an address, rather than only for other configuration.
    pub fn asks_for_addresses(&self) -> bool {
        self.addresses
    }

    /// The lease in use, if any.
    pub fn lease(&self) -> Option<&Lease> {
        self.lease.as_ref()
    }

    /// When `poll` or `transmission` next has work; `u64::MAX` for never.
    pub fn next_deadline(&self) -> u64 {
        let timer = match self.state {
            State::Bound | State::Informed => self.renew_at,
            State::Renewing => self.rebind_at,
            _ => u64::MAX,
        };
        // The lease's end, whatever the state, which is never without one.
        timer
            .min(self.expires_at)
            .min(self.send_at.unwrap_or(u64::MAX))
    }

    /// SplitMix64.
    fn next_random(&mut self) -> u64 {
        self.random = self.random.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.random;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    /// `timeout` changed by up to a tenth either way at random, or, if `upward`, only up (section 15).
    fn jitter(&mut self, timeout: u64, upward: bool) -> u64 {
        let tenth = timeout / 10;
        let random = self.next_random() % (2 * tenth + 1);
        if upward {
            timeout + random / 2 + 1
        } else {
            timeout - tenth + random
        }
    }

    /// Begin a new exchange of the current state's message, sending first at `at`.
    fn begin(&mut self, at: u64) {
        self.transaction = (self.next_random() & 0xFF_FFFF) as u32;
        self.started = at;
        self.timeout = 0;
        self.send_at = Some(at);
    }

    /// Give up what is leased, its server and its timers.
    fn forget(&mut self) {
        self.lease = None;
        self.server.clear();
        self.renew_at = u64::MAX;
        self.rebind_at = u64::MAX;
        self.expires_at = u64::MAX;
    }

    /// Give up what is leased, and solicit again from `now`: `Lost` if an address was leased.
    fn start_over(&mut self, now: u64) -> Option<Event> {
        let held = self.leased().is_some();
        self.forget();
        self.state = State::Soliciting;
        self.begin(now);
        held.then_some(Event::Lost)
    }

    /// The address leased was found to be another host's: give it up, decline it to its server, and then solicit another, never taking it again.
    pub fn conflict(&mut self, now: u64) -> Option<Event> {
        let address = self.leased()?.address;
        // Its server, or the one being asked for it again.
        let server = match &self.state {
            State::Requesting { server, .. } => server.clone(),
            _ => core::mem::take(&mut self.server),
        };
        self.forget();
        if self.declined.len() == DECLINED_LIMIT {
            self.declined.remove(0);
        }
        self.declined.push(address);
        self.state = State::Declining {
            server,
            address,
            attempts: 0,
        };
        self.begin(now);
        Some(Event::Lost)
    }

    /// Run the timers due at `now`: renewing at T1, rebinding at T2, giving the address up when it expires; or refreshing other configuration.
    pub fn poll(&mut self, now: u64) -> Option<Event> {
        if now >= self.expires_at {
            return self.start_over(now);
        }
        match self.state {
            State::Renewing if now >= self.rebind_at => {
                self.state = State::Rebinding;
                self.begin(now);
            }
            State::Bound if now >= self.renew_at => {
                self.state = State::Renewing;
                self.begin(now);
            }
            State::Informed if now >= self.renew_at => {
                self.state = State::Informing;
                self.begin(now);
            }
            _ => {}
        }
        None
    }

    /// The message to send at `now`, if one is due, scheduling the next.
    pub fn transmission(&mut self, now: u64) -> Option<Vec<u8>> {
        if self.send_at.is_none_or(|at| now < at) {
            return None;
        }
        let (kind, initial, maximum) = match self.state {
            State::Soliciting => (SOLICIT, SOLICIT_TIMEOUT, self.solicit_maximum),
            State::Requesting { .. } => (REQUEST, REQUEST_TIMEOUT, REQUEST_MAXIMUM),
            State::Renewing => (RENEW, RENEW_TIMEOUT, RENEW_MAXIMUM),
            State::Rebinding => (REBIND, RENEW_TIMEOUT, RENEW_MAXIMUM),
            State::Declining { .. } => (DECLINE, DECLINE_TIMEOUT, u64::MAX),
            State::Informing => (
                INFORMATION_REQUEST,
                INFORMATION_TIMEOUT,
                self.information_maximum,
            ),
            State::Bound | State::Informed => {
                unreachable!("a configured client sends nothing until its timers run")
            }
        };
        // Requests and Declines are sent so many times: then a Request for an address held is made to any server, as a Rebind; and otherwise the client solicits.
        if let State::Requesting { attempts, .. } | State::Declining { attempts, .. } =
            &mut self.state
        {
            *attempts += 1;
            let limit = if kind == REQUEST {
                REQUEST_ATTEMPTS
            } else {
                DECLINE_ATTEMPTS
            };
            if *attempts > limit {
                if self.leased().is_some() {
                    self.state = State::Rebinding;
                    self.begin(now);
                } else {
                    self.start_over(now);
                }
                return self.transmission(now);
            }
        }
        // The first timeout, then each about double the last, within the maximum; a Solicit's first only ever later (section 15).
        self.timeout = if self.timeout == 0 {
            self.jitter(initial, kind == SOLICIT)
        } else if 2 * self.timeout < maximum {
            let doubled = 2 * self.timeout;
            self.jitter(doubled, false)
        } else {
            self.jitter(maximum, false)
        };
        self.send_at = Some(now + self.timeout);
        Some(self.message(kind, now))
    }

    /// A message of `kind`, sent at `now`.
    fn message(&self, kind: u8, now: u64) -> Vec<u8> {
        let mut message = Vec::with_capacity(96);
        message.push(kind);
        message.extend_from_slice(&self.transaction.to_be_bytes()[1..]);
        let mut option = |code: u16, data: &[u8]| {
            message.extend_from_slice(&code.to_be_bytes());
            message.extend_from_slice(&(data.len() as u16).to_be_bytes());
            message.extend_from_slice(data);
        };
        option(OPTION_CLIENT, &self.duid);
        // Hundredths of a second since the exchange began, at most 0xFFFF.
        let elapsed = (now.saturating_sub(self.started) / (SECOND / 100)).min(0xFFFF) as u16;
        option(OPTION_ELAPSED, &elapsed.to_be_bytes());
        // The options asked for: DNS servers, and the greatest timeout of this kind of message, with the refresh time for other configuration (sections 18.2.1 and 18.2.6); a Decline asks for nothing.
        let requested: &[u16] = match kind {
            INFORMATION_REQUEST => &[OPTION_DNS, OPTION_REFRESH, OPTION_INFORMATION_MAXIMUM],
            DECLINE => &[],
            _ => &[OPTION_DNS, OPTION_SOLICIT_MAXIMUM],
        };
        if !requested.is_empty() {
            let codes: Vec<u8> = requested
                .iter()
                .flat_map(|code| code.to_be_bytes())
                .collect();
            option(OPTION_REQUESTED, &codes);
        }
        // The server, for those messages addressed to one, and the address the association holds.
        let address = match &self.state {
            State::Requesting {
                server, address, ..
            }
            | State::Declining {
                server, address, ..
            } => {
                option(OPTION_SERVER, server);
                Some(*address)
            }
            State::Renewing => {
                option(OPTION_SERVER, &self.server);
                self.leased().map(|leased| leased.address)
            }
            State::Rebinding => self.leased().map(|leased| leased.address),
            _ => None,
        };
        if kind != INFORMATION_REQUEST {
            // The identity association, with the address it asks for again, if any, and no lifetimes or times of its own to ask for.
            let mut association = Vec::with_capacity(40);
            association.extend_from_slice(&IAID.to_be_bytes());
            association.extend_from_slice(&[0; 8]);
            if let Some(address) = address {
                association.extend_from_slice(&OPTION_ADDRESS.to_be_bytes());
                association.extend_from_slice(&24u16.to_be_bytes());
                association.extend_from_slice(&address.octets());
                association.extend_from_slice(&[0; 8]);
            }
            option(OPTION_IA_NA, &association);
        }
        message
    }

    fn leased(&self) -> Option<Leased> {
        self.lease.as_ref().and_then(|lease| lease.address)
    }

    /// Take a message from a server, received at `now`.
    pub fn receive(&mut self, bytes: &[u8], now: u64) -> Option<Event> {
        let message = Message::parse(bytes)?;
        // One to this client, in this exchange, from a server that says which.
        if message.transaction != self.transaction
            || message.client.as_deref() != Some(&self.duid[..])
            || message.server.is_none()
        {
            return None;
        }
        let server = message.server.clone().expect("checked above");
        // A server's greatest timeouts, within their range (sections 18.2.9 and 18.2.10).
        let seconds = |value: Option<u32>| {
            value
                .filter(|value| MAXIMUM_RANGE.contains(value))
                .map(|value| u64::from(value) * SECOND)
        };
        self.solicit_maximum = seconds(message.solicit_maximum).unwrap_or(self.solicit_maximum);
        self.information_maximum =
            seconds(message.information_maximum).unwrap_or(self.information_maximum);
        match (&self.state, message.kind) {
            (State::Soliciting, ADVERTISE) => {
                let leased = message.leased(&self.declined)?;
                self.state = State::Requesting {
                    server,
                    address: leased.address,
                    attempts: 0,
                };
                self.begin(now);
                None
            }
            // A failure, such as UnspecFail, is retried, as Renews and Rebinds are (section 18.2.10); a refusal of the address, solicited again from the start.
            (
                State::Requesting {
                    server: requested, ..
                },
                REPLY,
            ) if *requested == server && message.status == SUCCESS => {
                match message.leased(&self.declined) {
                    Some(leased) => self.bind(server, leased, &message, now),
                    None => self.start_over(now),
                }
            }
            (State::Renewing, REPLY) if server == self.server => {
                self.rebound(server, &message, now)
            }
            (State::Rebinding, REPLY) => self.rebound(server, &message, now),
            // The server heard the Decline, whatever it says (section 18.2.10).
            (
                State::Declining {
                    server: declined, ..
                },
                REPLY,
            ) if *declined == server => self.start_over(now),
            (State::Informing, REPLY) if message.status == SUCCESS => {
                let refresh = message
                    .refresh
                    .unwrap_or(REFRESH_DEFAULT)
                    .max(REFRESH_MINIMUM);
                self.state = State::Informed;
                self.send_at = None;
                self.renew_at = Self::after(now, refresh);
                let lease = Lease {
                    address: None,
                    dns: message.dns,
                };
                self.lease = Some(lease.clone());
                Some(Event::Configured(lease))
            }
            _ => None,
        }
    }

    /// A reply to a Renew or Rebind (section 18.2.10.1): the lease extended; asked for again of a server that has no binding for it; lost if a server says it is no longer valid; and otherwise, a failure or a reply that leaves it out, kept as it is, the message sent again.
    fn rebound(&mut self, server: Vec<u8>, message: &Message, now: u64) -> Option<Event> {
        let address = self.leased().expect("renewing a leased address").address;
        let association = message.association.as_ref()?;
        if message.status != SUCCESS {
            return None;
        }
        if association.status == NO_BINDING {
            self.state = State::Requesting {
                server,
                address,
                attempts: 0,
            };
            self.begin(now);
            return None;
        }
        let leased = association
            .addresses
            .iter()
            .find(|leased| leased.address == address)
            .copied()
            .filter(|_| association.status == SUCCESS)?;
        if leased.valid == 0 {
            return self.start_over(now);
        }
        self.bind(server, leased, message, now)
    }

    /// `seconds` after `now`; never for an infinite time.
    fn after(now: u64, seconds: u32) -> u64 {
        match seconds {
            INFINITE => u64::MAX,
            seconds => now.saturating_add(u64::from(seconds) * SECOND),
        }
    }

    /// Use `leased` from `server`, granted at `now` by `message`, whose identity association may set T1 and T2: half and four fifths of the preferred lifetime otherwise, or of the valid one if the address is not preferred, as section 21.4 suggests, T1 no later than T2, and no sooner than `RENEWAL_MINIMUM`.
    fn bind(
        &mut self,
        server: Vec<u8>,
        leased: Leased,
        message: &Message,
        now: u64,
    ) -> Option<Event> {
        let association = message
            .association
            .as_ref()
            .expect("a lease comes in an association");
        let lifetime = if leased.preferred > 0 {
            leased.preferred
        } else {
            leased.valid
        };
        let default = |fraction: u64| match lifetime {
            INFINITE => INFINITE,
            lifetime => ((u64::from(lifetime) * fraction / 10) as u32).max(RENEWAL_MINIMUM),
        };
        let rebinding = match association.rebinding {
            0 => default(8),
            rebinding => rebinding,
        };
        let renewal = match association.renewal {
            0 => default(5),
            renewal => renewal,
        }
        .min(rebinding);
        self.state = State::Bound;
        self.send_at = None;
        self.server = server;
        self.renew_at = Self::after(now, renewal);
        self.rebind_at = Self::after(now, rebinding);
        self.expires_at = Self::after(now, leased.valid);
        let lease = Lease {
            address: Some(leased),
            dns: message.dns.clone(),
        };
        self.lease = Some(lease.clone());
        Some(Event::Configured(lease))
    }
}

#[cfg(test)]
mod tests;
