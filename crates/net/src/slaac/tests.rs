// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use crate::icmpv6::PrefixInformation;
use alloc::vec;

const MAC: MacAddress = MacAddress([0x52, 0x54, 0, 0x12, 0x34, 0x56]);
const LINK_LOCAL: Ipv6Addr = Ipv6Addr::new(0xFE80, 0, 0, 0, 0x5054, 0xFF, 0xFE12, 0x3456);
const GLOBAL: Ipv6Addr = Ipv6Addr::new(0x2001, 0xDB8, 1, 0, 0x5054, 0xFF, 0xFE12, 0x3456);
const ROUTER: Ipv6Addr = Ipv6Addr::new(0xFE80, 0, 0, 0, 0, 0, 0, 1);
/// An address beyond every prefix here.
const REMOTE_FOR_TESTS: Ipv6Addr = Ipv6Addr::new(0x2001, 0xDB8, 9, 0, 0, 0, 0, 1);
const DNS: Ipv6Addr = Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 0x53);

fn prefix() -> Prefix {
    Prefix::new(GLOBAL, 64)
}

fn information(valid: u32, preferred: u32) -> PrefixInformation {
    PrefixInformation {
        prefix: prefix(),
        on_link: true,
        autonomous: true,
        valid,
        preferred,
    }
}

fn advertisement(lifetime: u16, prefixes: Vec<PrefixInformation>) -> RouterAdvertisement {
    RouterAdvertisement {
        lifetime,
        prefixes,
        ..RouterAdvertisement::default()
    }
}

fn poll(client: &mut Client, now: u64) -> Vec<Transmission> {
    let mut transmissions = Vec::new();
    client.poll(now, &mut transmissions);
    transmissions
}

/// A client whose link-local address has been taken, at the returned time.
fn started() -> (Client, u64) {
    let mut client = Client::new(MAC, 7, 0);
    let start = client.next_deadline();
    poll(&mut client, start);
    let now = start + PROBE_WAIT;
    poll(&mut client, now);
    client.take_change();
    (client, now)
}

#[test]
fn derives_the_interface_identifier() {
    assert_eq!(identifier(MAC), 0x5054_00FF_FE12_3456);
    assert_eq!(
        Prefix::LINK_LOCAL.with_identifier(identifier(MAC)),
        LINK_LOCAL
    );
}

#[test]
fn takes_the_link_local_address_once_unanswered() {
    let mut client = Client::new(MAC, 7, 0);
    let start = client.next_deadline();
    assert!(start < START_DELAY, "{start}");
    assert!(client.is_tentative(LINK_LOCAL));
    assert_eq!(client.tentative().collect::<Vec<_>>(), vec![LINK_LOCAL]);
    assert_eq!(poll(&mut client, start - 1), vec![]);
    assert_eq!(
        poll(&mut client, start),
        vec![
            Transmission::Probe(LINK_LOCAL),
            Transmission::RouterSolicitation(None)
        ],
        "a probe, and a solicitation from the unspecified address while tentative"
    );
    assert_eq!(client.take_change(), None);
    assert_eq!(client.next_deadline(), start + PROBE_WAIT);
    assert_eq!(poll(&mut client, start + PROBE_WAIT), vec![]);
    assert!(!client.is_tentative(LINK_LOCAL));
    let configuration = client.take_change().expect("taken");
    assert_eq!(
        configuration.addresses,
        vec![Assigned {
            address: LINK_LOCAL,
            prefix: Prefix::LINK_LOCAL,
            preferred: true
        }]
    );
    assert_eq!(client.take_change(), None, "once");
    // Later solicitations come from the link-local address.
    let next = client.next_deadline();
    assert!(near(next - start, 4), "{next}");
    assert_eq!(
        poll(&mut client, next),
        vec![Transmission::RouterSolicitation(Some(LINK_LOCAL))]
    );
    // Seeds spread the start.
    assert_ne!(Client::new(MAC, 8, 0).next_deadline(), start);
}

/// Whether `interval` is within a tenth of `seconds`, as solicitations' jitter leaves it.
fn near(interval: u64, seconds: u64) -> bool {
    let expected = seconds * SECOND;
    (expected - expected / 10..expected + expected / 10).contains(&interval)
}

#[test]
fn solicits_less_often_while_unanswered() {
    let mut client = Client::new(MAC, 7, 0);
    let mut times = Vec::new();
    while times.len() < 15 {
        let now = client.next_deadline();
        let sent = poll(&mut client, now);
        if sent
            .iter()
            .any(|transmission| matches!(transmission, Transmission::RouterSolicitation(_)))
        {
            times.push(now);
        }
    }
    let expected = [
        4, 4, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 3600, 3600,
    ];
    let intervals: Vec<_> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
    for (&interval, &seconds) in intervals.iter().zip(&expected) {
        assert!(near(interval, seconds), "{intervals:?}");
    }
    // Jittered, not exact.
    assert!(
        intervals
            .iter()
            .zip(expected)
            .any(|(&interval, seconds)| interval != seconds * SECOND)
    );
}

#[test]
fn autoconfigures_from_advertisements() {
    let (mut client, now) = started();
    let mut ad = advertisement(1800, vec![information(86_400, 14_400)]);
    ad.hop_limit = 32;
    ad.mtu = Some(1400);
    ad.managed = true;
    ad.dns = vec![(DNS, 600)];
    client.advertise(ROUTER, &ad, now);
    // The router, prefix, and the rest are taken at once; the address once probed.
    let configuration = client.take_change().expect("changed");
    assert_eq!(configuration.routers, vec![ROUTER]);
    assert_eq!(configuration.on_link, vec![prefix()]);
    assert_eq!(configuration.dns, vec![DNS]);
    assert_eq!((configuration.hop_limit, configuration.mtu), (32, 1400));
    assert!(configuration.managed && !configuration.other);
    assert_eq!(configuration.addresses.len(), 1, "tentative");
    assert!(client.is_tentative(GLOBAL));
    assert_eq!(client.next_deadline(), now);
    assert_eq!(poll(&mut client, now), vec![Transmission::Probe(GLOBAL)]);
    assert_eq!(poll(&mut client, now + PROBE_WAIT), vec![]);
    let configuration = client.take_change().expect("taken");
    assert!(configuration.has(GLOBAL) && configuration.has(LINK_LOCAL));
    // Solicitation stopped with the advertisement.
    assert_eq!(
        client.next_deadline(),
        now + 600 * SECOND,
        "the DNS server's expiry"
    );
    // The same advertisement again changes nothing.
    client.advertise(ROUTER, &ad, now + 2 * SECOND);
    assert_eq!(client.take_change(), None);
    // Routing: on the link, link-local, or through the router.
    let on_link = Ipv6Addr::new(0x2001, 0xDB8, 1, 0, 0, 0, 0, 9);
    let remote = Ipv6Addr::new(0x2001, 0xDB8, 2, 0, 0, 0, 0, 9);
    assert_eq!(configuration.next_hop(on_link), Some(on_link));
    assert_eq!(configuration.next_hop(ROUTER), Some(ROUTER));
    assert_eq!(configuration.next_hop(remote), Some(ROUTER));
    assert_eq!(configuration.source(remote), Some(GLOBAL));
    assert_eq!(configuration.source(ROUTER), Some(LINK_LOCAL));
    assert_eq!(Configuration::default().next_hop(remote), None);
    assert_eq!(Configuration::default().source(remote), None);
}

#[test]
fn ignores_prefixes_it_cannot_use() {
    let (mut client, now) = started();
    let mut odd = information(86_400, 14_400);
    odd.prefix = Prefix::new(GLOBAL, 48);
    let mut link_local = information(86_400, 14_400);
    link_local.prefix = Prefix::LINK_LOCAL;
    let mut not_autonomous = information(86_400, 14_400);
    not_autonomous.prefix = Prefix::new(Ipv6Addr::new(0x2001, 0xDB8, 3, 0, 0, 0, 0, 0), 64);
    not_autonomous.autonomous = false;
    let inverted = information(100, 200);
    let ad = advertisement(0, vec![odd, link_local, not_autonomous, inverted]);
    client.advertise(ROUTER, &ad, now);
    assert_eq!(client.tentative().count(), 0);
    let configuration = client.take_change().expect("on-link prefixes");
    assert_eq!(
        configuration.on_link,
        vec![odd.prefix, not_autonomous.prefix, prefix()],
        "a prefix whose lifetimes make no address is still on the link"
    );
    assert!(
        configuration.routers.is_empty(),
        "a lifetime of zero is no default router"
    );
    // A prefix for addresses but not on the link: an address, but its prefix is reached through routers.
    let off_link = PrefixInformation {
        on_link: false,
        ..information(86_400, 14_400)
    };
    client.advertise(ROUTER, &advertisement(0, vec![off_link]), now);
    assert!(client.is_tentative(GLOBAL));
    assert_eq!(client.take_change(), None);
    // MTUs outside IPv6's minimum and the link's are ignored; a hop limit of zero leaves it.
    let mut ad = advertisement(0, vec![]);
    ad.mtu = Some(1200);
    client.advertise(ROUTER, &ad, now);
    ad.mtu = Some(9000);
    client.advertise(ROUTER, &ad, now);
    assert_eq!(client.take_change(), None);
}

#[test]
fn follows_lifetimes() {
    let (mut client, now) = started();
    client.advertise(
        ROUTER,
        &advertisement(30, vec![information(10_000, 100)]),
        now,
    );
    poll(&mut client, now);
    poll(&mut client, now + PROBE_WAIT);
    assert!(client.take_change().expect("taken").has(GLOBAL));
    // Deprecated after its preferred lifetime: kept, but not preferred.
    assert_eq!(
        client.next_deadline(),
        now + 30 * SECOND,
        "the router's expiry"
    );
    // Losing the last router starts soliciting again.
    assert_eq!(
        poll(&mut client, now + 30 * SECOND),
        vec![Transmission::RouterSolicitation(Some(LINK_LOCAL))]
    );
    let configuration = client.take_change().expect("router lost");
    assert!(configuration.routers.is_empty());
    poll(&mut client, now + 100 * SECOND);
    let configuration = client.take_change().expect("deprecated");
    let global = configuration
        .addresses
        .iter()
        .find(|assigned| assigned.address == GLOBAL);
    assert!(!global.expect("kept").preferred);
    let next = client.next_deadline();
    assert!(near(next - now - 100 * SECOND, 4), "the next solicitation");
    // A forged advertisement cannot end it early: its valid lifetime is cut to two hours at most.
    client.advertise(
        ROUTER,
        &advertisement(0, vec![information(0, 0)]),
        now + 100 * SECOND,
    );
    let later = now + 100 * SECOND + TWO_HOURS;
    poll(&mut client, later - 1);
    assert!(
        client
            .take_change()
            .is_none_or(|configuration| configuration.has(GLOBAL))
    );
    // Within two hours of the end, a lifetime shorter than what remains is ignored, and a longer one taken.
    let short = PrefixInformation {
        on_link: false,
        ..information(1, 0)
    };
    client.advertise(
        ROUTER,
        &advertisement(0, vec![short]),
        later - 3600 * SECOND,
    );
    poll(&mut client, later - 1);
    assert_eq!(client.take_change(), None);
    client.advertise(
        ROUTER,
        &advertisement(0, vec![information(1, 0)]),
        later - 1,
    );
    // Preferred again by a new advertisement.
    client.advertise(
        ROUTER,
        &advertisement(0, vec![information(10_000, 5_000)]),
        later - 1,
    );
    let configuration = client.take_change().expect("preferred again");
    let global = configuration
        .addresses
        .iter()
        .find(|assigned| assigned.address == GLOBAL);
    assert!(global.expect("kept").preferred);
    // Valid lifetimes that only lengthen are taken, and expire.
    poll(&mut client, later - 1 + 10_000 * SECOND);
    let configuration = client.take_change().expect("expired");
    assert!(!configuration.has(GLOBAL));
    assert!(configuration.on_link.is_empty());
    assert!(configuration.has(LINK_LOCAL));
}

#[test]
fn gives_up_duplicates() {
    let (mut client, now) = started();
    assert!(!client.conflict(LINK_LOCAL), "taken already");
    client.advertise(
        ROUTER,
        &advertisement(1800, vec![information(86_400, 14_400)]),
        now,
    );
    client.take_change();
    assert!(client.conflict(GLOBAL));
    assert!(!client.is_tentative(GLOBAL));
    assert_eq!(poll(&mut client, now), vec![], "no probe for it");
    let change = client.take_change().expect("reported");
    assert!(!change.has(GLOBAL), "never taken");
    assert_eq!(change.duplicates, vec![GLOBAL]);
    assert!(!client.has_failed());

    // Another host with the link-local address stops autoconfiguration: even after a global address was taken.
    let mut client = Client::new(MAC, 7, 0);
    client.advertise(
        ROUTER,
        &advertisement(1800, vec![information(86_400, 14_400)]),
        0,
    );
    poll(&mut client, 0);
    poll(&mut client, PROBE_WAIT);
    assert!(client.take_change().expect("global taken").has(GLOBAL));
    assert!(client.conflict(LINK_LOCAL));
    assert!(client.has_failed());
    assert!(client.take_change().expect("given up").addresses.is_empty());
    client.advertise(
        ROUTER,
        &advertisement(1800, vec![information(86_400, 14_400)]),
        2 * PROBE_WAIT,
    );
    assert_eq!(client.tentative().count(), 0, "advertisements ignored");
    assert_eq!(
        client.next_deadline(),
        1800 * SECOND,
        "only the router's expiry"
    );
    poll(&mut client, 1800 * SECOND);
    assert_eq!(poll(&mut client, 1800 * SECOND), vec![], "no solicitation");
}

#[test]
fn bounds_what_it_learns() {
    let (mut client, now) = started();
    let prefixes = (0..=ADDRESS_LIMIT as u16 + PREFIX_LIMIT as u16)
        .map(|index| PrefixInformation {
            prefix: Prefix::new(Ipv6Addr::new(0x2001, 0xDB8, index, 0, 0, 0, 0, 0), 64),
            ..information(86_400, 14_400)
        })
        .collect();
    let mut ad = advertisement(1800, prefixes);
    ad.dns = (0..10)
        .map(|index| (Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, index), u32::MAX))
        .collect();
    for index in 0..=ROUTER_LIMIT as u16 {
        client.advertise(Ipv6Addr::new(0xFE80, 0, 0, 0, 0, 0, 0, index + 1), &ad, now);
    }
    let configuration = client.take_change().expect("changed");
    assert_eq!(configuration.routers.len(), ROUTER_LIMIT);
    assert_eq!(configuration.on_link.len(), PREFIX_LIMIT);
    assert_eq!(configuration.dns.len(), SERVER_LIMIT);
    assert_eq!(
        client.tentative().count(),
        ADDRESS_LIMIT - 1,
        "with the link-local address"
    );
    // A router withdrawn with a lifetime of zero.
    client.advertise(
        Ipv6Addr::new(0xFE80, 0, 0, 0, 0, 0, 0, 1),
        &advertisement(0, vec![]),
        now,
    );
    assert_eq!(
        client.take_change().expect("withdrawn").routers.len(),
        ROUTER_LIMIT - 1
    );
    assert_eq!(until(now, u32::MAX), u64::MAX);
}

#[test]
fn keeps_soliciting_until_a_default_router_answers() {
    let mut client = Client::new(MAC, 7, 0);
    let start = client.next_deadline();
    poll(&mut client, start);
    // A router that is not a default router, advertising a prefix: still no default router, so still asking for one.
    client.advertise(
        ROUTER,
        &advertisement(0, vec![information(86_400, 14_400)]),
        start,
    );
    let next = client.next_deadline();
    let mut now = start;
    let mut solicited = 0;
    while now < start + 60 * SECOND {
        now = client.next_deadline();
        solicited += poll(&mut client, now)
            .iter()
            .filter(|transmission| matches!(transmission, Transmission::RouterSolicitation(_)))
            .count();
    }
    assert!(next <= start + PROBE_WAIT);
    assert!(solicited >= 3, "{solicited}");
    // A default router ends it: nothing is due until the router expires.
    client.advertise(ROUTER, &advertisement(1800, vec![]), now);
    assert_eq!(client.next_deadline(), now + 1800 * SECOND);
}

#[test]
fn does_not_remake_duplicate_addresses() {
    let (mut client, now) = started();
    let ad = advertisement(1800, vec![information(86_400, 14_400)]);
    client.advertise(ROUTER, &ad, now);
    assert!(client.conflict(GLOBAL));
    client.advertise(ROUTER, &ad, now + SECOND);
    assert!(!client.is_tentative(GLOBAL), "not made again");
    assert_eq!(poll(&mut client, now + SECOND), vec![]);
    // Other prefixes still give addresses, and the list of duplicates is bounded.
    for index in 0..=ADDRESS_LIMIT as u16 {
        let prefix = Prefix::new(
            Ipv6Addr::new(0x2001, 0xDB8, 0x100 + index, 0, 0, 0, 0, 0),
            64,
        );
        let other = PrefixInformation {
            prefix,
            ..information(86_400, 14_400)
        };
        client.advertise(ROUTER, &advertisement(1800, vec![other]), now + SECOND);
        assert!(client.conflict(prefix.with_identifier(identifier(MAC))));
    }
    assert_eq!(client.duplicates.len(), ADDRESS_LIMIT);
    // Once the address's valid lifetime would have ended, the prefix may be tried again.
    client.advertise(ROUTER, &ad, now + 86_400 * SECOND);
    assert!(client.is_tentative(GLOBAL), "made again");
    assert_eq!(
        client.duplicates.len(),
        ADDRESS_LIMIT - 1,
        "the others a second later"
    );
}

#[test]
fn takes_an_address_given_by_hand() {
    let fixed: Ipv6Addr = Ipv6Addr::new(0x2001, 0xDB8, 1, 0, 0, 0, 0, 5);
    let mut client = Client::fixed(MAC, 7, 0, fixed, Prefix::new(fixed, 64), Some(ROUTER));
    // The router and prefix at once; both addresses once probed for; no solicitation.
    let configuration = client.take_change().expect("router and prefix");
    assert_eq!(configuration.routers, vec![ROUTER]);
    assert_eq!(configuration.on_link, vec![Prefix::new(fixed, 64)]);
    assert!(configuration.addresses.is_empty());
    let start = client.next_deadline();
    assert_eq!(
        poll(&mut client, start),
        vec![Transmission::Probe(LINK_LOCAL), Transmission::Probe(fixed)]
    );
    poll(&mut client, start + PROBE_WAIT);
    let configuration = client.take_change().expect("addresses");
    assert!(configuration.has(fixed) && configuration.has(LINK_LOCAL));
    assert_eq!(configuration.source(REMOTE_FOR_TESTS), Some(fixed));
    // For good: nothing more is due, and advertisements change nothing.
    assert_eq!(client.next_deadline(), u64::MAX);
    client.advertise(
        ROUTER,
        &advertisement(0, vec![information(86_400, 14_400)]),
        start,
    );
    assert_eq!(client.take_change(), None);
    assert!(!client.is_tentative(GLOBAL));
    // Without a router, and in the link-local prefix, which is on the link already.
    let local = Ipv6Addr::new(0xFE80, 0, 0, 0, 0, 0, 0, 5);
    let mut client = Client::fixed(MAC, 7, 0, local, Prefix::new(local, 64), None);
    let configuration = client.take_change().expect("changed");
    assert!(configuration.routers.is_empty() && configuration.on_link.is_empty());
}

#[test]
fn takes_the_link_local_address_given_by_hand_once() {
    let mut client = Client::fixed(MAC, 7, 0, LINK_LOCAL, Prefix::LINK_LOCAL, None);
    let start = client.next_deadline();
    assert_eq!(
        poll(&mut client, start),
        vec![Transmission::Probe(LINK_LOCAL)]
    );
}
