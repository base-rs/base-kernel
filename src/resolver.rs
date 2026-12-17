// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Name resolution: `KernelSelector`'s `AddressResolution`, through a `NameResolver` chosen with the selector's type.
//!
//! `address_resolve` does what every resolver shares: it checks cancellation, rejects empty and NUL-containing names and services, maps the service to a port (numeric, or from a few well-known names), refuses names that are not IP literals when the hints ask for a numeric host, and makes an entry of each address the resolver returns for each transport the hints allow, in the resolver's order. The resolver, between, turns a name into IP addresses. It is a type parameter, so that an image links only the resolvers it uses, and chosen when the scheduler's type is: `Literals` by default, which knows IP literals, the absent name and `localhost`; a tuple tries its members in turn, so that `(Literals, Hosts, Dns)` would consult a hosts table and then DNS for what `Literals` declines.
//!
//! Where it differs from `getaddrinfo`: literals are what Rust's parsers accept, with a numeric IPv6 scope (`fe80::1%2`), but not `127.1`, octal or interface names; names under `localhost` are loopback, as RFC 6761 asks; without a family in the hints, the absent name and `localhost` are IPv4's alone, since IPv4 is what every image with it configures, or IPv6's in an image without it (the resolver does not yet consult the interface's IPv6 configuration, which comes with the DNS client), and IPv6 literals are returned unless `address_configured` asks for configured families only, which does not yet drop IPv4 before the interface has an address; raw and other socket types are refused as `InvalidHints`; only `domain`, `http` and `https` are known by name; and a name whose addresses are all of a family not asked for is `NameNotFound`.

// Only the kernel's selector, and the tests, run the pipeline.
#![cfg_attr(
    not(any(target_os = "hermit", test)),
    expect(dead_code, reason = "the selector that resolves is the kernel's")
)]

use base_scheduler::{
    AddressHints, AddressInfo, AddressResolveError, AddressResolveErrorKind, AddressService,
    Cancellation, OperationResult, SocketDomain, SocketProtocol, SocketType,
};
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether the image can reach `address`: any address; or, built without IPv4, IPv6's alone, so that IPv4's are left out, as `getaddrinfo` leaves out a family the host has no address of.
#[cfg(feature = "ipv4")]
fn reachable(_: SocketAddr) -> bool {
    true
}

#[cfg(not(feature = "ipv4"))]
fn reachable(address: SocketAddr) -> bool {
    address.is_ipv6()
}

/// What the selector offers the resolver it calls: so far, whether the selector has closed, which a resolver that waits should heed. Resolvers that reach the network, such as a DNS client, are to find its operations here.
pub struct ResolverContext<'a> {
    closed: &'a AtomicBool,
}

// Resolvers hold a context across awaits in futures that must be `Send`: it must stay `Send` and `Sync`.
struct Shareable<T: Send + Sync>(std::marker::PhantomData<T>);
const _: Option<Shareable<ResolverContext<'static>>> = None;

impl<'a> ResolverContext<'a> {
    pub(crate) fn new(closed: &'a AtomicBool) -> Self {
        Self { closed }
    }

    /// A context of no selector, which never closes: for calling a resolver directly, as its tests do.
    pub fn detached() -> ResolverContext<'static> {
        static OPEN: AtomicBool = AtomicBool::new(false);
        ResolverContext { closed: &OPEN }
    }

    /// Whether the selector has closed, so that a lookup should end.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

/// How a `KernelSelector` turns names into IP addresses: its type parameter.
///
/// In a tuple, a resolver declines (`None`) the names that are not its own, so that the next may take them: what it answers, addresses or an error, `NameNotFound` included, is final.
pub trait NameResolver: Send + Sync + 'static {
    /// Resolve `name`, or, when it is absent, the addresses for binding (with `hints.passive`) or connecting to this host: addresses in order of preference, with any IPv6 flow information and scope, whose ports the selector replaces with the service's, and which it filters by family and expands by transport; or a failure; or `None`, declining the name, for the next resolver of a tuple, or as `NameNotFound` if none takes it. The selector has validated the name, which, with `hints.numeric_host`, is an IP literal or absent.
    fn resolve(
        &self,
        context: &ResolverContext<'_>,
        name: Option<&str>,
        hints: AddressHints,
        cancellation: &Cancellation,
    ) -> impl Future<Output = Result<Option<Vec<SocketAddr>>, AddressResolveError>> + Send;
}

/// An IP literal, with an IPv6 address's numeric scope after `%`.
fn literal(name: &str) -> Option<SocketAddr> {
    if let Ok(address) = name.parse::<IpAddr>() {
        return Some(SocketAddr::new(address, 0));
    }
    let (address, scope) = name.split_once('%')?;
    Some(SocketAddrV6::new(address.parse().ok()?, 0, 0, scope.parse().ok()?).into())
}

/// IP literals, the absent name, and `localhost` and its subdomains (RFC 6761), without any lookup; other names are declined. The absent name and `localhost` are IPv4's, unless the hints ask for IPv6.
#[derive(Clone, Copy, Debug, Default)]
pub struct Literals;

impl NameResolver for Literals {
    async fn resolve(
        &self,
        _: &ResolverContext<'_>,
        name: Option<&str>,
        hints: AddressHints,
        _: &Cancellation,
    ) -> Result<Option<Vec<SocketAddr>>, AddressResolveError> {
        // IPv6's own addresses when asked for, or when the image leaves IPv4 out.
        let ipv6 = hints.domain == Some(SocketDomain::Ipv6) || cfg!(not(feature = "ipv4"));
        let local = |unspecified: bool| {
            let address = match (ipv6, unspecified) {
                (false, false) => IpAddr::V4(Ipv4Addr::LOCALHOST),
                (false, true) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                (true, false) => IpAddr::V6(Ipv6Addr::LOCALHOST),
                (true, true) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            };
            SocketAddr::new(address, 0)
        };
        Ok(match name {
            None => Some(vec![local(hints.passive)]),
            Some(name) => match literal(name) {
                Some(address) => Some(vec![address]),
                None if is_localhost(name) => Some(vec![local(false)]),
                None => None,
            },
        })
    }
}

/// `localhost`, or a name under it, with or without the root's trailing dot.
fn is_localhost(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name).as_bytes();
    let tail = name.len().saturating_sub(b"localhost".len());
    name[tail..].eq_ignore_ascii_case(b"localhost") && (tail == 0 || name[tail - 1] == b'.')
}

/// Resolvers tried in turn, each given what those before it declined.
macro_rules! chain {
    ($($resolver:ident $value:ident),+) => {
        impl<$($resolver: NameResolver),+> NameResolver for ($($resolver,)+) {
            async fn resolve(
                &self,
                context: &ResolverContext<'_>,
                name: Option<&str>,
                hints: AddressHints,
                cancellation: &Cancellation,
            ) -> Result<Option<Vec<SocketAddr>>, AddressResolveError> {
                let ($($value,)+) = self;
                $(
                    if let Some(addresses) = $value.resolve(context, name, hints, cancellation).await? {
                        return Ok(Some(addresses));
                    }
                )+
                Ok(None)
            }
        }
    };
}

chain!(A a, B b);
chain!(A a, B b, C c);
chain!(A a, B b, C c, D d);

/// The service names known without a services database.
const SERVICES: &[(&str, u16)] = &[("domain", 53), ("http", 80), ("https", 443)];

fn failure(kind: AddressResolveErrorKind, message: &str) -> io::Error {
    AddressResolveError {
        kind,
        code: None,
        message: message.to_owned(),
        system_error: None,
    }
    .into()
}

fn invalid(input: &str) -> io::Result<()> {
    if input.is_empty() || input.contains('\0') {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty or NUL-containing resolver input",
        ))
    } else {
        Ok(())
    }
}

/// The transports the hints allow, in the order entries are made for each address.
fn transports(hints: &AddressHints) -> io::Result<Vec<(SocketType, SocketProtocol)>> {
    use {SocketProtocol::*, SocketType::*};
    let all = [(Stream, Tcp), (Datagram, Udp)];
    let allowed: Vec<_> = all
        .into_iter()
        .filter(|(kind, protocol)| {
            hints.socket_type.is_none_or(|wanted| wanted == *kind)
                && hints.protocol.is_none_or(|wanted| wanted == *protocol)
        })
        .collect();
    if allowed.is_empty() {
        return Err(failure(
            AddressResolveErrorKind::InvalidHints,
            "no transport matches the socket type and protocol",
        ));
    }
    Ok(allowed)
}

/// Resolve `name` and `service` with `resolver`, as `AddressResolution::address_resolve` does: see the module's documentation.
pub(crate) async fn address_resolve(
    resolver: &impl NameResolver,
    context: &ResolverContext<'_>,
    name: Option<&str>,
    service: AddressService<'_>,
    hints: AddressHints,
    cancellation: &Cancellation,
) -> OperationResult<Vec<AddressInfo>> {
    cancellation.check()?;
    if let Some(name) = name {
        invalid(name)?;
    }
    let port = match service {
        AddressService::Port(port) => port,
        AddressService::Name(service) => {
            invalid(service)?;
            match service.parse() {
                Ok(port) => port,
                Err(_) => SERVICES
                    .iter()
                    .find(|(known, _)| *known == service)
                    .map(|&(_, port)| port)
                    .ok_or_else(|| {
                        failure(
                            AddressResolveErrorKind::ServiceUnavailable,
                            "unknown service name",
                        )
                    })?,
            }
        }
    };
    let transports = transports(&hints)?;
    if hints.numeric_host && name.is_some_and(|name| literal(name).is_none()) {
        return Err(failure(AddressResolveErrorKind::NameNotFound, "not a numeric host").into());
    }
    let not_found = || failure(AddressResolveErrorKind::NameNotFound, "name not found");
    let addresses = resolver
        .resolve(context, name, hints, cancellation)
        .await
        .map_err(io::Error::from)?
        .ok_or_else(not_found)?;
    let entries: Vec<_> = addresses
        .into_iter()
        .map(|mut address| {
            address.set_port(port);
            address
        })
        // With `address_configured`, IPv6 addresses are left out: the resolver does not yet consult whether the interface has a global IPv6 address, as `getaddrinfo`'s `AI_ADDRCONFIG` would.
        .filter(|address| {
            hints
                .domain
                .is_none_or(|domain| SocketDomain::from(*address) == domain)
                && !(hints.address_configured && address.is_ipv6())
                && reachable(*address)
        })
        .flat_map(|address| {
            transports
                .iter()
                .map(move |&(socket_type, protocol)| AddressInfo {
                    address,
                    socket_type,
                    protocol: Some(protocol),
                })
        })
        .collect();
    if entries.is_empty() {
        return Err(not_found().into());
    }
    Ok(entries)
}

#[cfg(test)]
mod tests;
