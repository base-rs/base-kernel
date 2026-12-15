// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Name resolution: `KernelSelector`'s `AddressResolution`, through a `NameResolver` chosen with the selector's type.
//!
//! `address_resolve` does what every resolver shares: it checks cancellation, rejects empty and NUL-containing names and services, maps the service to a port (numeric, or from a few well-known names), refuses names that are not IP literals when the hints ask for a numeric host, and makes an entry of each address the resolver returns for each transport the hints allow, in the resolver's order. The resolver, between, turns a name into IP addresses. It is a type parameter, so that an image links only the resolvers it uses, and chosen when the scheduler's type is: `Literals` by default, which knows IP literals, the absent name and `localhost`; a tuple tries its members in turn, so that `(Literals, Hosts, Dns)` would consult a hosts table and then DNS for what `Literals` declines.

// Only the kernel's selector, and the tests, run the pipeline.
#![cfg_attr(
    not(any(target_os = "hermit", test)),
    expect(dead_code, reason = "the selector that resolves is the kernel's")
)]

use base_scheduler::{
    AddressHints, AddressInfo, AddressResolveError, AddressResolveErrorKind, AddressService,
    Cancellation, OperationResult, SocketAddress, SocketDomain, SocketProtocol, SocketType,
};
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// How a `KernelSelector` turns names into IP addresses: its type parameter.
pub trait NameResolver: Send + Sync + 'static {
    /// Resolve `name`, or, when it is absent, the addresses for binding (with `hints.passive`) or connecting to this host: IP addresses in order of preference, which the selector filters by family and expands by transport; or a failure; or `None`, declining the name, for the next resolver of a tuple, or as `NameNotFound` if none takes it. The selector has validated the name, which, with `hints.numeric_host`, is an IP literal or absent.
    fn resolve(
        &self,
        name: Option<&str>,
        hints: AddressHints,
        cancellation: &Cancellation,
    ) -> impl Future<Output = Result<Option<Vec<IpAddr>>, AddressResolveError>> + Send;
}

/// IP literals, the absent name, and `localhost` and its subdomains (RFC 6761), without any lookup; other names are declined. The absent name and `localhost` are IPv4's, unless the hints ask for IPv6.
#[derive(Clone, Copy, Debug, Default)]
pub struct Literals;

impl NameResolver for Literals {
    async fn resolve(
        &self,
        name: Option<&str>,
        hints: AddressHints,
        _: &Cancellation,
    ) -> Result<Option<Vec<IpAddr>>, AddressResolveError> {
        let ipv6 = hints.domain == Some(SocketDomain::Ipv6);
        let local = |unspecified: bool| match (ipv6, unspecified) {
            (false, false) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            (false, true) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            (true, false) => IpAddr::V6(Ipv6Addr::LOCALHOST),
            (true, true) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        };
        Ok(match name {
            None => Some(vec![local(hints.passive)]),
            Some(name) => match name.parse::<IpAddr>() {
                Ok(address) => Some(vec![address]),
                Err(_) if is_localhost(name) => Some(vec![local(false)]),
                Err(_) => None,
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
                name: Option<&str>,
                hints: AddressHints,
                cancellation: &Cancellation,
            ) -> Result<Option<Vec<IpAddr>>, AddressResolveError> {
                let ($($value,)+) = self;
                $(
                    if let Some(addresses) = $value.resolve(name, hints, cancellation).await? {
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
    if hints.numeric_host && name.is_some_and(|name| name.parse::<IpAddr>().is_err()) {
        return Err(failure(AddressResolveErrorKind::NameNotFound, "not a numeric host").into());
    }
    let not_found = || failure(AddressResolveErrorKind::NameNotFound, "name not found");
    let addresses = resolver
        .resolve(name, hints, cancellation)
        .await
        .map_err(io::Error::from)?
        .ok_or_else(not_found)?;
    let entries: Vec<_> = addresses
        .into_iter()
        .map(|address| SocketAddress::new(address, port))
        // Only IPv4 is configured: with `address_configured`, IPv6 addresses are left out.
        .filter(|address| {
            hints
                .domain
                .is_none_or(|domain| SocketDomain::from(*address) == domain)
                && !(hints.address_configured && address.is_ipv6())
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
