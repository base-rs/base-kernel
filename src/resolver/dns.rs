// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! `Dns`: names looked up with the DNS servers the interface is configured with (`ResolverNetwork::name_servers`), as a stub resolver does (RFC 1035), asking them to recurse.
//!
//! A name's IPv6 and IPv4 addresses are asked for together, an AAAA and an A query sent to a server at once: only the family the hints ask for, if they do; with `address_configured`, only the families the host has an address of; and in an image without IPv4, IPv6's alone. The servers are asked in turn, twice through, each given `TIMEOUT` to answer what is still unanswered, so that a server that answers one family and drops the other's queries, as some broken middleboxes do, costs every round before the addresses it gave are returned, as with `getaddrinfo`: a server that fails, refuses, or answers with more than fits a datagram is passed over for the next. Each query has a random ID, and is sent from a socket of its own on a random port, and only an answer from the server it was sent to, with its ID and question, is taken (RFC 5452).
//!
//! Answers are remembered for their time to live, at most a day; negative answers for the time their zone gives (RFC 2308), at most an hour, and not at all if it gives none; in a cache of at most `CACHE_LIMIT` names and kinds, which forgets those that expire soonest first.
//!
//! The addresses are ordered as RFC 6724's default policy orders them for a host with one interface: IPv6's first if the host has a global IPv6 address, IPv4's first otherwise; within a family, as the server gave them.
//!
//! Not yet: search domains, since a name is taken as fully qualified; TCP, for answers too large for a datagram; retrying without EDNS0, or passing on at once, when a server answers without its question, as some do to EDNS0 they do not understand (FORMERR), which is waited out as no answer; and validating DNSSEC, which is left to the recursive server. IPv6's addresses come first with a global IPv6 address even without an IPv6 router, which RFC 6724 would count unusable.

use super::{ResolverContext, is_localhost, literal};
use crate::NameResolver;
use base_kernel_net::dns::{self, Outcome, TYPE_A, TYPE_AAAA};
use base_scheduler::{
    AddressHints, AddressResolveError, AddressResolveErrorKind, Cancellation, SocketDomain,
};
use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// How long a server has to answer.
pub const TIMEOUT: Duration = Duration::from_secs(2);
/// How many times through the servers.
const ROUNDS: usize = 2;
/// The most names and kinds remembered.
pub const CACHE_LIMIT: usize = 512;
/// The longest an answer, and a negative answer, is remembered, in seconds.
const TTL_LIMIT: u32 = 86_400;
const NEGATIVE_TTL_LIMIT: u32 = 3_600;
const NANOSECONDS: u64 = 1_000_000_000;

/// What is known of a name's addresses of one kind.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
    Addresses(Vec<IpAddr>),
    /// The name has none of the kind.
    NoData,
    /// The name does not exist.
    NoSuchName,
}

/// A name, as `dns::normalize` makes it, and a kind, `TYPE_A` or `TYPE_AAAA`.
type Key = (Vec<u8>, u16);

/// Names looked up by DNS: see the module's documentation. Declines the absent name, IP literals and `localhost`, which are `Literals`', and every name when there is no network, as for a detached context: so `(Literals, Dns)` is the resolver of an image that looks names up.
#[derive(Debug, Default)]
pub struct Dns {
    /// What is remembered, and when it expires, in nanoseconds of the network's clock.
    cache: Mutex<BTreeMap<Key, (u64, Answer)>>,
}

#[cfg(feature = "ipv4")]
fn asked(_: u16) -> bool {
    true
}

/// Without IPv4, its addresses are not asked for.
#[cfg(not(feature = "ipv4"))]
fn asked(kind: u16) -> bool {
    kind == TYPE_AAAA
}

fn error(
    kind: AddressResolveErrorKind,
    message: &str,
    system_error: Option<io::Error>,
) -> AddressResolveError {
    AddressResolveError {
        kind,
        code: None,
        message: message.to_owned(),
        system_error,
    }
}

impl Dns {
    fn cached(&self, key: &Key, now: u64) -> Option<Answer> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache
            .get(key)
            .filter(|(expires, _)| *expires > now)
            .map(|(_, answer)| answer.clone())
    }

    /// Remember `answer` for `ttl` seconds from `now`; for none, not at all.
    fn remember(&self, key: Key, answer: Answer, ttl: u32, now: u64) {
        if ttl == 0 {
            return;
        }
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= CACHE_LIMIT && !cache.contains_key(&key) {
            cache.retain(|_, (expires, _)| *expires > now);
            let soonest = cache
                .iter()
                .min_by_key(|(_, (expires, _))| *expires)
                .map(|(key, _)| key.clone());
            if cache.len() >= CACHE_LIMIT
                && let Some(soonest) = soonest
            {
                cache.remove(&soonest);
            }
        }
        cache.insert(
            key,
            (now.saturating_add(u64::from(ttl) * NANOSECONDS), answer),
        );
    }

    /// Take what `datagram` answers of the queries `pending`, each the index of its kind in `kinds` and its ID, into `answers`, which are still unanswered, remembering it.
    fn take(
        &self,
        datagram: &[u8],
        name: &str,
        pending: &[(usize, u16)],
        kinds: &[u16],
        answers: &mut [Option<Answer>],
        now: u64,
    ) {
        for &(index, id) in pending {
            let kind = kinds[index];
            let (answer, ttl) = match dns::parse(datagram, id, name, kind) {
                Some(Outcome::Addresses(records)) => {
                    let ttl = records.iter().map(|&(_, ttl)| ttl).min().unwrap_or(0);
                    let addresses = records.into_iter().map(|(address, _)| address).collect();
                    (Answer::Addresses(addresses), ttl.min(TTL_LIMIT))
                }
                Some(Outcome::NoData(ttl)) => {
                    (Answer::NoData, ttl.unwrap_or(0).min(NEGATIVE_TTL_LIMIT))
                }
                Some(Outcome::NoSuchName(ttl)) => {
                    (Answer::NoSuchName, ttl.unwrap_or(0).min(NEGATIVE_TTL_LIMIT))
                }
                // Not an answer to this query, or one to be had from another server.
                Some(Outcome::Truncated | Outcome::Failure(_)) | None => continue,
            };
            if answers[index].is_none() {
                self.remember((dns::normalize(name), kind), answer.clone(), ttl, now);
                answers[index] = Some(answer);
            }
        }
    }
}

impl NameResolver for Dns {
    async fn resolve(
        &self,
        context: &ResolverContext<'_>,
        name: Option<&str>,
        hints: AddressHints,
        cancellation: &Cancellation,
    ) -> Result<Option<Vec<SocketAddr>>, AddressResolveError> {
        let (Some(name), Some(network)) = (name, context.network()) else {
            return Ok(None);
        };
        if literal(name).is_some() || is_localhost(name) {
            return Ok(None);
        }
        if dns::query(0, name, TYPE_A).is_none() {
            return Err(error(
                AddressResolveErrorKind::NameNotFound,
                "not a DNS name",
                None,
            ));
        }
        let (ipv4, ipv6) = context.configured();
        let mut kinds = if ipv6 {
            vec![TYPE_AAAA, TYPE_A]
        } else {
            vec![TYPE_A, TYPE_AAAA]
        };
        kinds.retain(|&kind| {
            let (domain, configured) = if kind == TYPE_A {
                (SocketDomain::Ipv4, ipv4)
            } else {
                (SocketDomain::Ipv6, ipv6)
            };
            asked(kind)
                && hints.domain.is_none_or(|wanted| wanted == domain)
                && (configured || !hints.address_configured)
        });
        let normalized = dns::normalize(name);
        let now = network.now();
        let mut answers: Vec<Option<Answer>> = kinds
            .iter()
            .map(|&kind| self.cached(&(normalized.clone(), kind), now))
            .collect();
        let servers = network.name_servers();
        let mut failure = None;
        for server in (0..ROUNDS).flat_map(|_| &servers) {
            let pending: Vec<(usize, u16)> = (0..kinds.len())
                .filter(|&index| answers[index].is_none())
                .map(|index| (index, network.random() as u16))
                .collect();
            if pending.is_empty() {
                break;
            }
            let queries: Vec<Vec<u8>> = pending
                .iter()
                .map(|&(index, id)| {
                    dns::query(id, name, kinds[index]).expect("the name was found to be a DNS name")
                })
                .collect();
            let server = SocketAddr::new(*server, dns::PORT);
            // How many of the queries have their answer, of whatever outcome: not merely as many datagrams, which a duplicate or a spoofed reply would make.
            let answered = |datagrams: &[Vec<u8>]| {
                pending
                    .iter()
                    .filter(|&&(index, id)| {
                        datagrams
                            .iter()
                            .any(|datagram| dns::parse(datagram, id, name, kinds[index]).is_some())
                    })
                    .count()
            };
            match network
                .exchange(server, &queries, &answered, TIMEOUT, cancellation)
                .await
            {
                Ok(datagrams) => {
                    let now = network.now();
                    for datagram in &datagrams {
                        self.take(datagram, name, &pending, &kinds, &mut answers, now);
                    }
                }
                Err(exchange) => {
                    let exchange = io::Error::from(exchange);
                    // Cancelled, or the selector closed: no other server is to be asked.
                    if context.is_closed() || cancellation.check().is_err() {
                        return Err(error(
                            AddressResolveErrorKind::TemporaryFailure,
                            "the lookup was stopped",
                            Some(exchange),
                        ));
                    }
                    failure = Some(exchange);
                }
            }
        }
        let addresses: Vec<SocketAddr> = answers
            .iter()
            .flat_map(|answer| match answer {
                Some(Answer::Addresses(addresses)) => addresses.as_slice(),
                _ => &[],
            })
            .map(|&address| SocketAddr::new(address, 0))
            .collect();
        if !addresses.is_empty() {
            return Ok(Some(addresses));
        }
        if answers.iter().all(Option::is_some) || answers.contains(&Some(Answer::NoSuchName)) {
            return Err(error(
                AddressResolveErrorKind::NameNotFound,
                "the name has no addresses",
                None,
            ));
        }
        let message = if servers.is_empty() {
            "no DNS server is configured"
        } else {
            "no DNS server answered"
        };
        Err(error(
            AddressResolveErrorKind::TemporaryFailure,
            message,
            failure,
        ))
    }
}

#[cfg(test)]
mod tests;
