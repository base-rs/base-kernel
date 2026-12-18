// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::stand_in::{StandIn, silent};
use super::*;
use base_scheduler::OperationError;
use futures_lite::future::block_on;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Names it knows, counting the lookups that reach it.
#[derive(Default)]
struct Table {
    lookups: AtomicUsize,
}

impl NameResolver for Table {
    async fn resolve(
        &self,
        _: &ResolverContext<'_>,
        name: Option<&str>,
        _: AddressHints,
        _: &Cancellation,
    ) -> Result<Option<Vec<SocketAddr>>, AddressResolveError> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        match name {
            Some("example.test") => Ok(Some(vec![
                "10.0.0.1:0".parse().unwrap(),
                "[::2]:0".parse().unwrap(),
            ])),
            // With a port, flow information and a scope, of which the port is replaced.
            Some("scoped.test") => Ok(Some(vec![
                SocketAddrV6::new("fe80::1".parse().unwrap(), 9, 5, 3).into(),
            ])),
            Some("fail.test") => Err(AddressResolveError {
                kind: AddressResolveErrorKind::TemporaryFailure,
                code: Some(7),
                message: "try again".into(),
                system_error: None,
            }),
            _ => Ok(None),
        }
    }
}

/// Declines everything.
#[cfg(feature = "ipv4")]
struct Nothing;

#[cfg(feature = "ipv4")]
impl NameResolver for Nothing {
    async fn resolve(
        &self,
        _: &ResolverContext<'_>,
        _: Option<&str>,
        _: AddressHints,
        _: &Cancellation,
    ) -> Result<Option<Vec<SocketAddr>>, AddressResolveError> {
        Ok(None)
    }
}

fn resolve(
    resolver: &impl NameResolver,
    name: Option<&str>,
    service: AddressService<'_>,
    hints: AddressHints,
) -> OperationResult<Vec<AddressInfo>> {
    block_on(address_resolve(
        resolver,
        &ResolverContext::detached(),
        name,
        service,
        hints,
        &Cancellation::never(),
    ))
}

/// The addresses, types and protocols of a result, in order.
fn entries(result: OperationResult<Vec<AddressInfo>>) -> Vec<(String, SocketType, SocketProtocol)> {
    result
        .unwrap()
        .into_iter()
        .map(|entry| {
            (
                entry.address.to_string(),
                entry.socket_type,
                entry.protocol.unwrap(),
            )
        })
        .collect()
}

/// The kind of a resolver failure, or of a plain I/O error.
fn failure_kind(
    result: OperationResult<Vec<AddressInfo>>,
) -> Result<AddressResolveErrorKind, io::ErrorKind> {
    let Err(OperationError::Io(error)) = result else {
        panic!("not an I/O error");
    };
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<AddressResolveError>())
        .map(|inner| inner.kind)
        .ok_or(error.kind())
}

const PORT: AddressService<'static> = AddressService::Port(80);

fn hints() -> AddressHints {
    AddressHints::default()
}

// Of IPv4's addresses, which an image without IPv4 leaves out (see `leaves_out_ipv4_without_it`).
#[cfg(feature = "ipv4")]
#[test]
fn makes_an_entry_for_each_transport_of_each_address() {
    use {SocketProtocol::*, SocketType::*};
    assert_eq!(
        entries(resolve(&Literals, Some("10.1.2.3"), PORT, hints())),
        [
            ("10.1.2.3:80".into(), Stream, Tcp),
            ("10.1.2.3:80".into(), Datagram, Udp)
        ]
    );
    let stream = AddressHints {
        socket_type: Some(Stream),
        ..hints()
    };
    assert_eq!(
        entries(resolve(&Literals, Some("10.1.2.3"), PORT, stream)),
        [("10.1.2.3:80".into(), Stream, Tcp)]
    );
    let udp = AddressHints {
        protocol: Some(Udp),
        ..hints()
    };
    assert_eq!(
        entries(resolve(&Literals, Some("::1"), PORT, udp)),
        [("[::1]:80".into(), Datagram, Udp)]
    );
    for (socket_type, protocol) in [(Some(Stream), Some(Udp)), (Some(Raw), None)] {
        let impossible = AddressHints {
            socket_type,
            protocol,
            ..hints()
        };
        assert_eq!(
            failure_kind(resolve(&Literals, Some("10.1.2.3"), PORT, impossible)),
            Ok(AddressResolveErrorKind::InvalidHints)
        );
    }
}

/// Where the absent name and `localhost` lead without a family in the hints, and the absent name when passive: IPv4's loopback and wildcard, or IPv6's in an image without IPv4.
#[cfg(feature = "ipv4")]
const HERE: &str = "127.0.0.1:80";
#[cfg(feature = "ipv4")]
const EVERYWHERE: &str = "0.0.0.0:80";
#[cfg(not(feature = "ipv4"))]
const HERE: &str = "[::1]:80";
#[cfg(not(feature = "ipv4"))]
const EVERYWHERE: &str = "[::]:80";

#[test]
fn resolves_the_absent_name_and_localhost_to_this_host() {
    let first = |name, hints| entries(resolve(&Literals, name, PORT, hints))[0].0.clone();
    assert_eq!(first(None, hints()), HERE);
    let passive = AddressHints {
        passive: true,
        ..hints()
    };
    assert_eq!(first(None, passive), EVERYWHERE);
    let ipv6 = AddressHints {
        domain: Some(SocketDomain::Ipv6),
        ..hints()
    };
    assert_eq!(first(None, ipv6), "[::1]:80");
    assert_eq!(
        first(
            None,
            AddressHints {
                passive: true,
                ..ipv6
            }
        ),
        "[::]:80"
    );
    for name in ["localhost", "LocalHost.", "api.localhost", "a.b.localhost."] {
        assert_eq!(first(Some(name), hints()), HERE, "{name}");
    }
    assert_eq!(first(Some("localhost"), ipv6), "[::1]:80");
    for name in ["notlocalhost", "localhost.example", "local"] {
        assert_eq!(
            failure_kind(resolve(&Literals, Some(name), PORT, hints())),
            Ok(AddressResolveErrorKind::NameNotFound),
            "{name}"
        );
    }
}

// Of IPv4's addresses, which an image without IPv4 leaves out (see `leaves_out_ipv4_without_it`).
#[cfg(feature = "ipv4")]
#[test]
fn filters_addresses_by_family() {
    let table = Table::default();
    let ipv4 = AddressHints {
        domain: Some(SocketDomain::Ipv4),
        ..hints()
    };
    assert_eq!(
        entries(resolve(&table, Some("example.test"), PORT, ipv4)).len(),
        2
    );
    let configured = AddressHints {
        address_configured: true,
        ..hints()
    };
    let only_ipv4 = entries(resolve(&table, Some("example.test"), PORT, configured));
    assert!(
        only_ipv4
            .iter()
            .all(|(address, ..)| address == "10.0.0.1:80")
    );
    assert_eq!(
        failure_kind(resolve(
            &Literals,
            Some("10.1.2.3"),
            PORT,
            AddressHints {
                domain: Some(SocketDomain::Ipv6),
                ..hints()
            }
        )),
        Ok(AddressResolveErrorKind::NameNotFound),
        "no address of the family asked for"
    );
}

// Of IPv4's addresses, which an image without IPv4 leaves out (see `leaves_out_ipv4_without_it`).
#[cfg(feature = "ipv4")]
#[test]
fn keeps_the_families_configured_when_asked() {
    let configured = AddressHints {
        address_configured: true,
        ..hints()
    };
    let passive = AddressHints {
        passive: true,
        ..configured
    };
    let resolve_over = |network: &StandIn, name, hints| {
        entries(block_on(address_resolve(
            &Literals,
            &ResolverContext::over(network),
            name,
            PORT,
            hints,
            &Cancellation::never(),
        )))
        .len()
    };
    // IPv6 alone: IPv4's address is left out, but not loopback, nor the unspecified address to bind to.
    let mut network = StandIn::new(&[], silent);
    network.configured = (false, true);
    assert_eq!(resolve_over(&network, Some("2001:db8::1"), configured), 2);
    assert_eq!(resolve_over(&network, Some("localhost"), configured), 2);
    assert_eq!(resolve_over(&network, None, passive), 2);
    assert_eq!(resolve_over(&network, Some("::1"), configured), 2);
    assert_eq!(
        failure_kind(block_on(address_resolve(
            &Literals,
            &ResolverContext::over(&network),
            Some("10.1.2.3"),
            PORT,
            configured,
            &Cancellation::never(),
        ))),
        Ok(AddressResolveErrorKind::NameNotFound)
    );
    // Both: both kept.
    network.configured = (true, true);
    assert_eq!(resolve_over(&network, Some("10.1.2.3"), configured), 2);
    assert_eq!(resolve_over(&network, Some("2001:db8::1"), configured), 2);
}

// Of IPv4's addresses, which an image without IPv4 leaves out (see `leaves_out_ipv4_without_it`).
#[cfg(feature = "ipv4")]
#[test]
fn validates_before_resolving() {
    // The table sees each lookup first, and declines literals, which `Literals` takes.
    let chain = (Table::default(), Literals);
    let table = &chain.0;
    for (name, service) in [
        (Some(""), PORT),
        (Some("a\0b"), PORT),
        (Some("example.test"), AddressService::Name("")),
        (Some("example.test"), AddressService::Name("ht\0tp")),
    ] {
        assert_eq!(
            failure_kind(resolve(&chain, name, service, hints())),
            Err(io::ErrorKind::InvalidInput)
        );
    }
    let cancelled = Cancellation::new();
    cancelled.cancel();
    let result = block_on(address_resolve(
        &chain,
        &ResolverContext::detached(),
        Some("example.test"),
        PORT,
        hints(),
        &cancelled,
    ));
    assert!(matches!(result, Err(OperationError::Cancelled(_))));
    // A numeric host is required to be one, whatever the resolver knows.
    let numeric = AddressHints {
        numeric_host: true,
        ..hints()
    };
    assert_eq!(
        failure_kind(resolve(&chain, Some("example.test"), PORT, numeric)),
        Ok(AddressResolveErrorKind::NameNotFound)
    );
    assert_eq!(table.lookups.load(Ordering::SeqCst), 0);
    assert_eq!(
        entries(resolve(&chain, Some("10.1.2.3"), PORT, numeric)).len(),
        2
    );
    assert_eq!(
        table.lookups.load(Ordering::SeqCst),
        1,
        "literals reach the resolver too"
    );
}

// Of IPv4's addresses, which an image without IPv4 leaves out (see `leaves_out_ipv4_without_it`).
#[cfg(feature = "ipv4")]
#[test]
fn maps_services_to_ports() {
    let port = |service| {
        entries(resolve(&Literals, Some("10.1.2.3"), service, hints()))[0]
            .0
            .clone()
    };
    assert_eq!(port(AddressService::Name("http")), "10.1.2.3:80");
    assert_eq!(port(AddressService::Name("https")), "10.1.2.3:443");
    assert_eq!(port(AddressService::Name("8080")), "10.1.2.3:8080");
    assert_eq!(
        failure_kind(resolve(
            &Literals,
            Some("10.1.2.3"),
            AddressService::Name("gopher"),
            hints()
        )),
        Ok(AddressResolveErrorKind::ServiceUnavailable)
    );
}

#[test]
fn keeps_ipv6_scopes_and_flow_information() {
    let scoped = |name| {
        resolve(&(Literals, Table::default()), Some(name), PORT, hints())
            .unwrap()
            .into_iter()
            .map(|entry| entry.address)
            .collect::<Vec<_>>()
    };
    let expected: SocketAddr = SocketAddrV6::new("fe80::1".parse().unwrap(), 80, 0, 2).into();
    assert_eq!(scoped("fe80::1%2"), [expected, expected]);
    let expected: SocketAddr = SocketAddrV6::new("fe80::1".parse().unwrap(), 80, 5, 3).into();
    assert_eq!(scoped("scoped.test"), [expected, expected]);
    // A numeric scope is a literal; an interface's name is not.
    let numeric = AddressHints {
        numeric_host: true,
        ..hints()
    };
    assert_eq!(
        entries(resolve(&Literals, Some("fe80::1%2"), PORT, numeric)).len(),
        2
    );
    for name in ["fe80::1%eth0", "10.0.0.1%2", "fe80::1%"] {
        assert_eq!(
            failure_kind(resolve(&Literals, Some(name), PORT, numeric)),
            Ok(AddressResolveErrorKind::NameNotFound),
            "{name}"
        );
    }
}

#[test]
fn tells_resolvers_whether_the_selector_has_closed() {
    let closed = AtomicBool::new(false);
    let network = StandIn::new(&[], silent);
    let context = ResolverContext::new(&closed, &network);
    assert!(!context.is_closed());
    closed.store(true, Ordering::Release);
    assert!(context.is_closed());
    assert!(!ResolverContext::detached().is_closed());
    let direct = block_on(Literals.resolve(
        &ResolverContext::detached(),
        Some("10.1.2.3"),
        hints(),
        &Cancellation::never(),
    ));
    assert_eq!(direct.unwrap(), Some(vec!["10.1.2.3:0".parse().unwrap()]));
}

// Of IPv4's addresses, which an image without IPv4 leaves out (see `leaves_out_ipv4_without_it`).
#[cfg(feature = "ipv4")]
#[test]
fn tries_a_tuples_resolvers_in_turn() {
    let chain = (Literals, Table::default());
    assert_eq!(
        entries(resolve(&chain, Some("10.1.2.3"), PORT, hints())).len(),
        2
    );
    assert_eq!(
        chain.1.lookups.load(Ordering::SeqCst),
        0,
        "taken by the first"
    );
    assert_eq!(
        entries(resolve(&chain, Some("example.test"), PORT, hints())).len(),
        4
    );
    assert_eq!(chain.1.lookups.load(Ordering::SeqCst), 1);
    // A failure ends the chain, with its details.
    let chain = (Literals, Table::default(), Table::default());
    let result = resolve(&chain, Some("fail.test"), PORT, hints());
    assert_eq!(chain.2.lookups.load(Ordering::SeqCst), 0);
    let Err(OperationError::Io(error)) = result else {
        panic!("not an I/O error");
    };
    let inner = error
        .get_ref()
        .unwrap()
        .downcast_ref::<AddressResolveError>()
        .unwrap();
    assert_eq!(
        (inner.kind, inner.code, inner.message.as_str()),
        (
            AddressResolveErrorKind::TemporaryFailure,
            Some(7),
            "try again"
        )
    );
    // What every member declines is not found.
    let chain = (Nothing, Nothing, Nothing, Table::default());
    assert_eq!(
        failure_kind(resolve(&chain, Some("unknown.test"), PORT, hints())),
        Ok(AddressResolveErrorKind::NameNotFound)
    );
    assert_eq!(chain.3.lookups.load(Ordering::SeqCst), 1);
    // Failures end chains of every length.
    let pair = (Literals, Table::default());
    for result in [
        resolve(&pair, Some("fail.test"), PORT, hints()),
        resolve(&chain, Some("fail.test"), PORT, hints()),
    ] {
        assert_eq!(
            failure_kind(result),
            Ok(AddressResolveErrorKind::TemporaryFailure)
        );
    }
    assert_eq!(
        entries(resolve(&chain, Some("example.test"), PORT, hints())).len(),
        4
    );
}

/// Built without IPv4, its literals are not found.
#[cfg(not(feature = "ipv4"))]
#[test]
fn leaves_out_ipv4_without_it() {
    for name in ["127.0.0.1", "10.0.0.1"] {
        assert_eq!(
            failure_kind(resolve(&Literals, Some(name), PORT, hints())),
            Ok(AddressResolveErrorKind::NameNotFound),
            "{name}"
        );
    }
    assert_eq!(
        entries(resolve(&Literals, Some("::1"), PORT, hints()))[0].0,
        "[::1]:80"
    );
}
