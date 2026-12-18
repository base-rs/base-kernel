// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use crate::resolver::address_resolve;
use crate::resolver::stand_in::{StandIn, silent};
use base_scheduler::{AddressService, OperationError, OperationResult};
use futures_lite::future::block_on;
use std::net::Ipv6Addr;
use std::sync::atomic::AtomicBool;

const SERVER: &str = "192.0.2.53";
const SECOND: &str = "2001:db8::53";
const V4: [u8; 4] = [192, 0, 2, 1];
const V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 1);
const SERVFAIL: u8 = 2;
const NXDOMAIN: u8 = 3;

/// The kind a query asks for: its question's type, before its class and the OPT record.
fn kind(query: &[u8]) -> u16 {
    let end = query.len() - 11;
    u16::from_be_bytes([query[end - 4], query[end - 3]])
}

/// The reply to `query` with response code `code`, `answers` of the name asked about, and, if given, the zone's SOA record with its time to live and minimum.
fn reply(
    query: &[u8],
    code: u8,
    answers: &[(u16, u32, &[u8])],
    soa: Option<(u32, u32)>,
) -> Vec<u8> {
    let mut message = query[..query.len() - 11].to_vec();
    message[2] = 0x81;
    message[3] = 0x80 | code;
    message[7] = answers.len() as u8;
    message[9] = u8::from(soa.is_some());
    message[11] = 0;
    let mut record = |kind: u16, ttl: u32, data: &[u8]| {
        // The name, as a pointer to the question's.
        message.extend_from_slice(&[0xC0, 12]);
        message.extend_from_slice(&kind.to_be_bytes());
        message.extend_from_slice(&[0, 1]);
        message.extend_from_slice(&ttl.to_be_bytes());
        message.extend_from_slice(&(data.len() as u16).to_be_bytes());
        message.extend_from_slice(data);
    };
    for &(kind, ttl, data) in answers {
        record(kind, ttl, data);
    }
    if let Some((ttl, minimum)) = soa {
        // The root's names for the server and its keeper, then the serial, refresh, retry, expire and minimum.
        let mut data = vec![0, 0];
        for field in [1, 7200, 3600, 1_209_600, minimum] {
            data.extend_from_slice(&u32::to_be_bytes(field));
        }
        record(6, ttl, &data);
    }
    message
}

/// Each query answered: A with `V4` for 300 s, AAAA with `V6` for 600 s.
fn answering(_: SocketAddr, queries: &[Vec<u8>]) -> OperationResult<Vec<Vec<u8>>> {
    Ok(queries
        .iter()
        .map(|query| match kind(query) {
            TYPE_A => reply(query, 0, &[(TYPE_A, 300, &V4)], None),
            _ => reply(query, 0, &[(TYPE_AAAA, 600, &V6.octets())], None),
        })
        .collect())
}

/// Each query answered with `code` and nothing else.
fn failing(
    code: u8,
) -> impl Fn(SocketAddr, &[Vec<u8>]) -> OperationResult<Vec<Vec<u8>>> + Send + Sync {
    move |_, queries| {
        Ok(queries
            .iter()
            .map(|query| reply(query, code, &[], None))
            .collect())
    }
}

/// What a server replies to the queries.
type Reply = Box<dyn Fn(&[Vec<u8>]) -> OperationResult<Vec<Vec<u8>>> + Send + Sync>;

fn lookup(
    dns: &Dns,
    network: &StandIn,
    name: &str,
    hints: AddressHints,
) -> Result<Option<Vec<SocketAddr>>, AddressResolveError> {
    block_on(dns.resolve(
        &ResolverContext::over(network),
        Some(name),
        hints,
        &Cancellation::never(),
    ))
}

fn addresses(result: Result<Option<Vec<SocketAddr>>, AddressResolveError>) -> Vec<IpAddr> {
    result
        .unwrap()
        .unwrap()
        .iter()
        .map(SocketAddr::ip)
        .collect()
}

fn failure(
    result: Result<Option<Vec<SocketAddr>>, AddressResolveError>,
) -> (AddressResolveErrorKind, String) {
    let error = result.unwrap_err();
    (error.kind, error.message)
}

/// The kinds each exchange asked for, and of which server.
fn kinds_asked(network: &StandIn) -> Vec<(SocketAddr, Vec<u16>)> {
    network
        .take_asked()
        .into_iter()
        .map(|asked| {
            (
                asked.server,
                asked.queries.iter().map(|query| kind(query)).collect(),
            )
        })
        .collect()
}

fn at(server: &str) -> SocketAddr {
    SocketAddr::new(server.parse().unwrap(), 53)
}

#[cfg(feature = "ipv4")]
#[test]
fn asks_for_both_families_in_the_order_preferred() {
    let mut network = StandIn::new(&[SERVER], answering);
    let both = addresses(lookup(
        &Dns::default(),
        &network,
        "example.com",
        AddressHints::default(),
    ));
    assert_eq!(
        both,
        [IpAddr::from(V4), IpAddr::from(V6)],
        "IPv4's first, without a global IPv6 address"
    );
    let asked = network.take_asked();
    assert_eq!(asked.len(), 1, "both queries in one exchange");
    let queries = &asked[0].queries;
    assert_eq!(
        (asked[0].server, asked[0].answered, asked[0].timeout),
        (at(SERVER), true, TIMEOUT)
    );
    assert_eq!(
        queries.iter().map(|query| kind(query)).collect::<Vec<_>>(),
        [TYPE_A, TYPE_AAAA]
    );
    assert_ne!(queries[0][..2], queries[1][..2], "each with its own ID");
    network.configured = (true, true);
    let both = addresses(lookup(
        &Dns::default(),
        &network,
        "example.com",
        AddressHints::default(),
    ));
    assert_eq!(
        both,
        [IpAddr::from(V6), IpAddr::from(V4)],
        "IPv6's first, with one"
    );
    network.take_asked();
    // Only the family asked for; with `address_configured`, only those configured.
    for (domain, configured, expected) in [
        (Some(SocketDomain::Ipv4), false, vec![TYPE_A]),
        (Some(SocketDomain::Ipv6), false, vec![TYPE_AAAA]),
        (None, true, vec![TYPE_A]),
    ] {
        network.configured = (true, false);
        let hints = AddressHints {
            domain,
            address_configured: configured,
            ..AddressHints::default()
        };
        lookup(&Dns::default(), &network, "example.com", hints).unwrap();
        assert_eq!(
            kinds_asked(&network),
            [(at(SERVER), expected)],
            "{domain:?} {configured}"
        );
    }
    // None of them: no address, without asking.
    let nothing = AddressHints {
        domain: Some(SocketDomain::Ipv6),
        address_configured: true,
        ..AddressHints::default()
    };
    assert_eq!(
        failure(lookup(&Dns::default(), &network, "example.com", nothing)).0,
        AddressResolveErrorKind::NameNotFound
    );
    assert!(network.take_asked().is_empty());
}

#[cfg(not(feature = "ipv4"))]
#[test]
fn asks_for_ipv6_alone_without_ipv4() {
    let network = StandIn::new(&[SERVER], answering);
    let found = addresses(lookup(
        &Dns::default(),
        &network,
        "example.com",
        AddressHints::default(),
    ));
    assert_eq!(found, [IpAddr::from(V6)]);
    assert_eq!(kinds_asked(&network), [(at(SERVER), vec![TYPE_AAAA])]);
}

#[test]
fn remembers_answers_for_their_time_to_live() {
    let network = StandIn::new(&[SERVER], answering);
    let dns = Dns::default();
    let six = AddressHints {
        domain: Some(SocketDomain::Ipv6),
        ..AddressHints::default()
    };
    let first = addresses(lookup(&dns, &network, "Example.com.", six));
    assert_eq!(network.take_asked().len(), 1);
    // The same name, however written: remembered.
    assert_eq!(addresses(lookup(&dns, &network, "example.COM", six)), first);
    assert!(network.take_asked().is_empty());
    network.advance(599);
    lookup(&dns, &network, "example.com", six).unwrap();
    assert!(network.take_asked().is_empty());
    network.advance(1);
    lookup(&dns, &network, "example.com", six).unwrap();
    assert_eq!(
        kinds_asked(&network),
        [(at(SERVER), vec![TYPE_AAAA])],
        "expired"
    );
    // At most a day.
    let network = StandIn::new(&[SERVER], |_, queries: &[Vec<u8>]| {
        Ok(vec![reply(
            &queries[0],
            0,
            &[(TYPE_AAAA, u32::MAX, &V6.octets())],
            None,
        )])
    });
    lookup(&dns, &network, "long.example", six).unwrap();
    network.advance(86_399);
    lookup(&dns, &network, "long.example", six).unwrap();
    network.advance(1);
    lookup(&dns, &network, "long.example", six).unwrap();
    assert_eq!(network.take_asked().len(), 2);
}

#[test]
fn remembers_negative_answers_for_as_long_as_the_zone_says() {
    let six = AddressHints {
        domain: Some(SocketDomain::Ipv6),
        ..AddressHints::default()
    };
    // The lesser of the SOA record's time to live and minimum.
    let network = StandIn::new(&[SERVER], |_, queries: &[Vec<u8>]| {
        Ok(vec![reply(&queries[0], NXDOMAIN, &[], Some((60, 300)))])
    });
    let dns = Dns::default();
    for _ in 0..2 {
        assert_eq!(
            failure(lookup(&dns, &network, "nowhere.example", six)),
            (
                AddressResolveErrorKind::NameNotFound,
                String::from("the name has no addresses")
            )
        );
    }
    assert_eq!(network.take_asked().len(), 1);
    network.advance(60);
    lookup(&dns, &network, "nowhere.example", six).unwrap_err();
    assert_eq!(network.take_asked().len(), 1);
    // At most an hour; without an SOA record, not at all.
    let network = StandIn::new(&[SERVER], |_, queries: &[Vec<u8>]| {
        Ok(vec![reply(&queries[0], 0, &[], Some((100_000, 100_000)))])
    });
    lookup(&dns, &network, "empty.example", six).unwrap_err();
    network.advance(3_599);
    lookup(&dns, &network, "empty.example", six).unwrap_err();
    network.advance(1);
    lookup(&dns, &network, "empty.example", six).unwrap_err();
    assert_eq!(network.take_asked().len(), 2);
    let network = StandIn::new(&[SERVER], failing(NXDOMAIN));
    lookup(&dns, &network, "unsure.example", six).unwrap_err();
    lookup(&dns, &network, "unsure.example", six).unwrap_err();
    assert_eq!(network.take_asked().len(), 2);
}

#[cfg(feature = "ipv4")]
#[test]
fn takes_one_familys_addresses_without_the_others() {
    // AAAA: none; A: some.
    let network = StandIn::new(&[SERVER], |_, queries: &[Vec<u8>]| {
        Ok(queries
            .iter()
            .map(|query| match kind(query) {
                TYPE_A => reply(query, 0, &[(TYPE_A, 300, &V4)], None),
                _ => reply(query, 0, &[], None),
            })
            .collect())
    });
    let found = addresses(lookup(
        &Dns::default(),
        &network,
        "v4.example",
        AddressHints::default(),
    ));
    assert_eq!(found, [IpAddr::from(V4)]);
    // AAAA never answered, A answered, twice, which does not answer both: A's, after asking every server, twice, for AAAA.
    let network = StandIn::new(&[SERVER, SECOND], |_, queries: &[Vec<u8>]| {
        let answers: Vec<_> = queries
            .iter()
            .filter(|query| kind(query) == TYPE_A)
            .map(|query| reply(query, 0, &[(TYPE_A, 300, &V4)], None))
            .collect();
        Ok([answers.clone(), answers].concat())
    });
    let found = addresses(lookup(
        &Dns::default(),
        &network,
        "v4.example",
        AddressHints::default(),
    ));
    assert_eq!(found, [IpAddr::from(V4)]);
    assert!(
        !network.asked.lock().unwrap()[0].answered,
        "one query's answer, twice, does not answer the other"
    );
    assert_eq!(
        kinds_asked(&network),
        [
            (at(SERVER), vec![TYPE_A, TYPE_AAAA]),
            (at(SECOND), vec![TYPE_AAAA]),
            (at(SERVER), vec![TYPE_AAAA]),
            (at(SECOND), vec![TYPE_AAAA]),
        ]
    );
    // A name that does not exist, by one answer, while the other is never had.
    let network = StandIn::new(&[SERVER], |_, queries: &[Vec<u8>]| {
        Ok(vec![reply(&queries[0], NXDOMAIN, &[], None)])
    });
    assert_eq!(
        failure(lookup(
            &Dns::default(),
            &network,
            "nowhere.example",
            AddressHints::default()
        ))
        .0,
        AddressResolveErrorKind::NameNotFound
    );
}

#[test]
fn passes_over_servers_that_do_not_answer() {
    let six = AddressHints {
        domain: Some(SocketDomain::Ipv6),
        ..AddressHints::default()
    };
    // Failing, refusing, truncating, answering another query, or unreachable: the next server is asked.
    let first: [Reply; 5] = [
        Box::new(|queries| failing(SERVFAIL)(at(SERVER), queries)),
        Box::new(|queries| failing(5)(at(SERVER), queries)),
        Box::new(|queries| {
            let mut answer = reply(&queries[0], 0, &[], None);
            answer[2] |= 0x02;
            Ok(vec![answer])
        }),
        Box::new(|queries| {
            let mut answer = answering(at(SERVER), queries)?;
            answer[0][1] ^= 1;
            Ok(answer)
        }),
        Box::new(|_| Err(io::Error::from(io::ErrorKind::HostUnreachable).into())),
    ];
    for (index, first) in first.into_iter().enumerate() {
        let network = StandIn::new(&[SERVER, SECOND], move |server, queries| {
            if server == at(SERVER) {
                first(queries)
            } else {
                answering(server, queries)
            }
        });
        let found = addresses(lookup(&Dns::default(), &network, "x.example", six));
        assert_eq!(found, [IpAddr::from(V6)], "{index}");
        // A failure, a refusal or a truncated answer ends the first exchange at once; another query's answer, or none, does not.
        let answered: Vec<bool> = network
            .take_asked()
            .iter()
            .map(|asked| asked.answered)
            .collect();
        assert_eq!(answered, [index < 3, true], "{index}");
    }
    // An answer that comes twice is taken once.
    let network = StandIn::new(&[SERVER], |server, queries: &[Vec<u8>]| {
        let answers = answering(server, queries)?;
        Ok([answers.clone(), answers].concat())
    });
    assert_eq!(
        addresses(lookup(&Dns::default(), &network, "x.example", six)),
        [IpAddr::from(V6)]
    );
    // None answering: each asked twice, then a temporary failure, with the last error.
    let network = StandIn::new(&[SERVER, SECOND], |server, queries: &[Vec<u8>]| {
        if server == at(SERVER) {
            Err(io::Error::from(io::ErrorKind::HostUnreachable).into())
        } else {
            silent(server, queries)
        }
    });
    let error = lookup(&Dns::default(), &network, "x.example", six).unwrap_err();
    assert_eq!(
        (error.kind, error.message.as_str()),
        (
            AddressResolveErrorKind::TemporaryFailure,
            "no DNS server answered"
        )
    );
    assert_eq!(
        error.system_error.unwrap().kind(),
        io::ErrorKind::HostUnreachable
    );
    assert_eq!(network.take_asked().len(), 4);
    // None configured: a temporary failure, since one may be learned.
    let network = StandIn::new(&[], silent);
    assert_eq!(
        failure(lookup(&Dns::default(), &network, "x.example", six)),
        (
            AddressResolveErrorKind::TemporaryFailure,
            String::from("no DNS server is configured")
        )
    );
}

#[test]
fn declines_what_is_not_its_own() {
    let network = StandIn::new(&[SERVER], answering);
    let dns = Dns::default();
    let hints = AddressHints::default();
    for name in [
        "192.0.2.1",
        "2001:db8::1",
        "fe80::1%2",
        "localhost",
        "a.localhost.",
    ] {
        assert_eq!(lookup(&dns, &network, name, hints).unwrap(), None, "{name}");
    }
    let never = Cancellation::never();
    let context = ResolverContext::over(&network);
    assert_eq!(
        block_on(dns.resolve(&context, None, hints, &never)).unwrap(),
        None
    );
    let detached = ResolverContext::detached();
    assert_eq!(
        block_on(dns.resolve(&detached, Some("example.com"), hints, &never)).unwrap(),
        None
    );
    assert!(network.take_asked().is_empty());
    // What cannot be a DNS name cannot be found.
    for name in ["a..example", &"x".repeat(64)] {
        assert_eq!(
            failure(lookup(&dns, &network, name, hints)),
            (
                AddressResolveErrorKind::NameNotFound,
                String::from("not a DNS name")
            )
        );
    }
}

#[test]
fn stops_when_cancelled_or_the_selector_closes() {
    let six = AddressHints {
        domain: Some(SocketDomain::Ipv6),
        ..AddressHints::default()
    };
    let stopping = |_: SocketAddr, _: &[Vec<u8>]| -> OperationResult<Vec<Vec<u8>>> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe).into())
    };
    let network = StandIn::new(&[SERVER, SECOND], stopping);
    let closed = AtomicBool::new(true);
    let context = ResolverContext::new(&closed, &network);
    let error =
        block_on(Dns::default().resolve(&context, Some("x.example"), six, &Cancellation::never()))
            .unwrap_err();
    assert_eq!(
        (error.kind, error.message.as_str()),
        (
            AddressResolveErrorKind::TemporaryFailure,
            "the lookup was stopped"
        )
    );
    assert_eq!(network.take_asked().len(), 1, "no other server asked");
    // Cancelled during the exchange: reported as cancelled, through the selector's pipeline.
    let cancellation = Cancellation::new();
    let token = cancellation.clone();
    let network = StandIn::new(&[SERVER, SECOND], move |_, _| {
        token.cancel();
        Err(OperationError::from(token.check().unwrap_err()))
    });
    let result = block_on(address_resolve(
        &Dns::default(),
        &ResolverContext::over(&network),
        Some("x.example"),
        AddressService::Port(443),
        six,
        &cancellation,
    ));
    assert!(matches!(result, Err(OperationError::Cancelled(_))));
    assert_eq!(network.take_asked().len(), 1);
}

#[cfg(feature = "ipv4")]
#[test]
fn serves_the_selector_after_literals() {
    let network = StandIn::new(&[SERVER], answering);
    let resolve = |name| {
        block_on(address_resolve(
            &(crate::Literals, Dns::default()),
            &ResolverContext::over(&network),
            Some(name),
            AddressService::Name("https"),
            AddressHints::default(),
            &Cancellation::never(),
        ))
        .unwrap()
        .into_iter()
        .map(|entry| entry.address)
        .collect::<Vec<_>>()
    };
    let found = resolve("example.com");
    assert_eq!(found.len(), 4, "TCP and UDP for each");
    assert_eq!(found[0], SocketAddr::new(IpAddr::from(V4), 443));
    assert_eq!(resolve("localhost")[0], "127.0.0.1:443".parse().unwrap());
    assert_eq!(network.take_asked().len(), 1);
}

#[test]
fn forgets_what_expires_soonest_when_full() {
    let dns = Dns::default();
    let key = |index: usize| (index.to_be_bytes().to_vec(), TYPE_A);
    for index in 0..CACHE_LIMIT {
        dns.remember(key(index), Answer::NoData, index as u32 + 1, 0);
    }
    let length = || dns.cache.lock().unwrap().len();
    let has = |index| dns.cache.lock().unwrap().contains_key(&key(index));
    // A new name displaces the one expiring soonest; one remembered again displaces none.
    dns.remember((b"new".to_vec(), TYPE_A), Answer::NoData, 10, 0);
    assert_eq!(length(), CACHE_LIMIT);
    assert!(!has(0) && has(1));
    dns.remember(key(1), Answer::NoData, 1_000, 0);
    assert_eq!(length(), CACHE_LIMIT);
    assert!(has(2));
    // Those expired make room first: the 98 left of the first 100 and the new name.
    dns.remember(
        (b"later".to_vec(), TYPE_A),
        Answer::NoData,
        10,
        100 * NANOSECONDS,
    );
    assert_eq!(length(), CACHE_LIMIT - 98);
    assert!(has(1), "remembered again, for longer");
    assert_eq!(dns.cached(&key(2), 0), None, "forgotten");
    assert_eq!(dns.cached(&key(200), 0), Some(Answer::NoData));
}
