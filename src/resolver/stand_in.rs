// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A stand-in for the network, for testing resolvers: a clock that tests move, random numbers counted up, and servers that answer as a test scripts them, every exchange recorded.

use super::{Exchange, ResolverNetwork};
use base_scheduler::{Cancellation, OperationResult};
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// How the servers answer an exchange: given the server and the queries, the datagrams that come back.
type Script = Box<dyn Fn(SocketAddr, &[Vec<u8>]) -> OperationResult<Vec<Vec<u8>>> + Send + Sync>;

/// An exchange, as the resolver asked for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Asked {
    pub(super) server: SocketAddr,
    pub(super) queries: Vec<Vec<u8>>,
    /// Whether what the servers sent back answered every query, as the resolver judged it.
    pub(super) answered: bool,
    pub(super) timeout: Duration,
}

/// Servers that never answer: every exchange times out with nothing.
pub(super) fn silent(_: SocketAddr, _: &[Vec<u8>]) -> OperationResult<Vec<Vec<u8>>> {
    Ok(Vec::new())
}

pub(super) struct StandIn {
    /// What `configured` says.
    pub(super) configured: (bool, bool),
    pub(super) servers: Vec<IpAddr>,
    /// The clock, in nanoseconds.
    pub(super) now: AtomicU64,
    random: AtomicU64,
    script: Script,
    pub(super) asked: Mutex<Vec<Asked>>,
}

impl StandIn {
    /// A host with an IPv4 address and no global IPv6 one, whose `servers` answer as `script` says.
    pub(super) fn new(
        servers: &[&str],
        script: impl Fn(SocketAddr, &[Vec<u8>]) -> OperationResult<Vec<Vec<u8>>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            configured: (true, false),
            servers: servers
                .iter()
                .map(|server| server.parse().unwrap())
                .collect(),
            now: AtomicU64::new(1_000_000_000),
            random: AtomicU64::new(0x1000),
            script: Box::new(script),
            asked: Mutex::new(Vec::new()),
        }
    }

    /// Move the clock on by `seconds`.
    pub(super) fn advance(&self, seconds: u64) {
        self.now
            .fetch_add(seconds * 1_000_000_000, Ordering::SeqCst);
    }

    /// The exchanges asked for so far, forgetting them.
    pub(super) fn take_asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

impl ResolverNetwork for StandIn {
    fn now(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }

    fn random(&self) -> u64 {
        self.random.fetch_add(1, Ordering::SeqCst)
    }

    fn name_servers(&self) -> Vec<IpAddr> {
        self.servers.clone()
    }

    fn configured(&self) -> (bool, bool) {
        self.configured
    }

    fn exchange<'a>(
        &'a self,
        server: SocketAddr,
        queries: &'a [Vec<u8>],
        answered: &'a (dyn Fn(&[Vec<u8>]) -> usize + Sync),
        timeout: Duration,
        _: &'a Cancellation,
    ) -> Exchange<'a> {
        let replies = (self.script)(server, queries);
        self.asked.lock().unwrap().push(Asked {
            server,
            queries: queries.to_vec(),
            answered: replies
                .as_deref()
                .is_ok_and(|replies| answered(replies) == queries.len()),
            timeout,
        });
        Box::pin(std::future::ready(replies))
    }
}
