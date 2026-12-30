// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! DHCPv6 on the interface, as GCP's and AWS's routers ask for it: started by an advertisement's flags, its address probed for and used, and lost.

use super::*;
use crate::dhcpv6;

/// The address and DNS server the server leases, and the server's own identifier.
const LEASED: Ipv6Addr = Ipv6Addr::new(0x2001, 0xDB8, 7, 0, 0, 0, 0, 0x42);
const DNS: Ipv6Addr = Ipv6Addr::new(0x2001, 0xDB8, 7, 0, 0, 0, 0, 0x53);
const DUID: &[u8] = &[0, 3, 0, 1, 2, 2, 2, 2, 2, 2];

/// A router advertisement with `flags` (0x80 for managed addresses, 0x40 for other configuration) and no prefix, as GCE's is.
fn flagged_advertisement(flags: u8) -> Vec<u8> {
    let mut message = vec![icmpv6::ROUTER_ADVERTISEMENT, 0, 0, 0, 64, flags, 0x07, 0x08];
    message.extend_from_slice(&[0; 8]);
    message.extend_from_slice(&[1, 1]);
    message.extend_from_slice(&ROUTER.0);
    icmp_frame(
        (ROUTER, ROUTER_LINK_LOCAL),
        (ipv6::multicast_mac(ipv6::ALL_NODES), ipv6::ALL_NODES),
        255,
        message,
    )
}

fn option(code: u16, data: &[u8]) -> Vec<u8> {
    let mut bytes = code.to_be_bytes().to_vec();
    bytes.extend_from_slice(&(data.len() as u16).to_be_bytes());
    bytes.extend_from_slice(data);
    bytes
}

/// A client's DHCPv6 message, checked to be sent from the link-local address to the servers' group: its type, transaction and options.
fn sent_dhcpv6(frame: &[u8]) -> (u8, [u8; 3], Vec<u8>) {
    let (mac, source, destination, payload) = sent_udp6(frame);
    assert_eq!(
        (mac, source, destination),
        (
            ipv6::multicast_mac(dhcpv6::SERVERS),
            at(LINK_LOCAL, dhcpv6::CLIENT_PORT),
            at(dhcpv6::SERVERS, dhcpv6::SERVER_PORT)
        )
    );
    (
        payload[0],
        [payload[1], payload[2], payload[3]],
        payload[4..].to_vec(),
    )
}

/// The client identifier among a message's options, which come first.
fn client_option(options: &[u8]) -> Vec<u8> {
    let length = usize::from(u16::from_be_bytes([options[2], options[3]]));
    options[..4 + length].to_vec()
}

/// A server's answer of `kind` to `request`, from the peer's link-local address, with `options` after the identifiers.
fn answer(request: &[u8], kind: u8, options: &[Vec<u8>]) -> Vec<u8> {
    let (_, transaction, sent) = sent_dhcpv6(request);
    let mut message = vec![kind];
    message.extend_from_slice(&transaction);
    message.extend(client_option(&sent));
    message.extend(option(2, DUID));
    for option in options {
        message.extend_from_slice(option);
    }
    udp6(
        at(PEER_LINK_LOCAL, dhcpv6::SERVER_PORT),
        at(LINK_LOCAL, dhcpv6::CLIENT_PORT),
        &message,
    )
}

/// An IA_NA leasing `LEASED` for an hour, and the DNS server.
fn grant() -> [Vec<u8>; 2] {
    let mut address = LEASED.octets().to_vec();
    address.extend_from_slice(&1_800u32.to_be_bytes());
    address.extend_from_slice(&3_600u32.to_be_bytes());
    let mut association = vec![0, 0, 0, 1];
    association.extend_from_slice(&600u32.to_be_bytes());
    association.extend_from_slice(&1_200u32.to_be_bytes());
    association.extend(option(5, &address));
    [option(3, &association), option(23, &DNS.octets())]
}

/// Run `stack` until it sends something, returning that and the time.
fn until_sent(stack: &mut Stack) -> (Vec<Vec<u8>>, u64) {
    loop {
        let (sent, now) = advance(stack);
        if !sent.is_empty() {
            return (sent, now);
        }
    }
}

/// A stack told by its router that addresses come from DHCPv6, its Solicit sent; that Solicit, and the time.
fn soliciting() -> (Stack, Vec<u8>, u64) {
    let (mut stack, now) = configured();
    let mut frames = Frames::default();
    stack.receive(
        &flagged_advertisement(0x80),
        now,
        &mut frames,
        &mut Vec::new(),
    );
    assert!(stack.ipv6().managed);
    let (mut sent, now) = until_sent(&mut stack);
    assert_eq!(sent.len(), 1);
    let solicit = sent.remove(0);
    assert_eq!(sent_dhcpv6(&solicit).0, 1);
    (stack, solicit, now)
}

/// A stack leasing `LEASED`, its Request sent and answered but the address not yet probed for; and the time.
fn leased() -> (Stack, u64) {
    let (mut stack, solicit, now) = soliciting();
    let mut frames = Frames::default();
    stack.receive(
        &answer(&solicit, 2, &grant()),
        now,
        &mut frames,
        &mut Vec::new(),
    );
    // The Request, at once.
    assert_eq!(frames.sent.len(), 1);
    let request = frames.sent.remove(0);
    assert_eq!(sent_dhcpv6(&request).0, 3);
    stack.receive(
        &answer(&request, 7, &grant()),
        now,
        &mut frames,
        &mut Vec::new(),
    );
    assert!(
        stack
            .ipv6()
            .addresses
            .iter()
            .all(|assigned| assigned.address != LEASED)
    );
    assert!(stack.slaac.as_ref().unwrap().is_tentative(LEASED));
    (stack, now)
}

#[test]
fn leases_an_address_and_uses_it() {
    let (mut stack, granted) = leased();
    // Its DNS server, at once; the address once probed for.
    let change = stack.take_ipv6_change().unwrap();
    assert_eq!(change.dns, vec![DNS]);
    let (sent, _) = until_sent(&mut stack);
    let (_, header, message) = sent_icmp(&sent[0]);
    assert_eq!(header.source, Ipv6Addr::UNSPECIFIED);
    assert_eq!(
        message,
        Message::NeighborSolicitation {
            target: LEASED,
            source_link: None
        }
    );
    let (_, now) = advance(&mut stack);
    let change = stack.take_ipv6_change().unwrap();
    assert!(change.has(LEASED));
    assert_eq!(change.source(REMOTE), Some(LEASED));
    // Datagrams beyond the link go from it, through the router.
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let socket = stack.open_udp();
    stack
        .bind_udp(socket, at(Ipv6Addr::UNSPECIFIED, 7))
        .unwrap();
    let sent = stack.send_udp(
        socket,
        Some(at(REMOTE, 9)),
        &[b"hello"],
        false,
        now,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(sent, Ok(5));
    assert_eq!(
        sent_udp6(&frames.sent[0]),
        (ROUTER, at(LEASED, 7), at(REMOTE, 9), b"hello".to_vec())
    );
    // Answered at its address.
    let reply = udp6(at(REMOTE, 9), at(LEASED, 7), b"hi");
    stack.receive(&reply, now, &mut frames, &mut wakers);
    let datagram = stack.take_received(socket).unwrap().unwrap();
    assert_eq!(&datagram.payload[..], b"hi");
    // Renewed at T1, to the server, from the link-local address, and granted: kept, and nothing changes.
    let (sent, at_renewal) = until_sent(&mut stack);
    assert_eq!(at_renewal, granted + 600 * 1_000_000_000);
    assert_eq!(sent_dhcpv6(&sent[0]).0, 5);
    stack.receive(
        &answer(&sent[0], 7, &grant()),
        at_renewal,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(stack.take_ipv6_change(), None);
    // Renewed again at the next T1: the server has no binding for it, so it is asked for again, and kept meanwhile.
    let (sent, at_renewal) = until_sent(&mut stack);
    assert_eq!(at_renewal, granted + 1_200 * 1_000_000_000);
    let renew = &sent[0];
    assert_eq!(sent_dhcpv6(renew).0, 5);
    let mut frames = Frames::default();
    let association = |inner: &[u8]| option(3, &[[0, 0, 0, 1].as_slice(), &[0; 8], inner].concat());
    let mut status = 3u16.to_be_bytes().to_vec();
    status.extend_from_slice(b"no binding");
    let refusal = answer(renew, 7, &[association(&option(13, &status))]);
    stack.receive(&refusal, at_renewal, &mut frames, &mut Vec::new());
    assert_eq!(stack.take_ipv6_change(), None);
    let request = frames.sent.remove(0);
    assert_eq!(sent_dhcpv6(&request).0, 3);
    // Then said to be no longer valid: given up, and solicited again.
    let mut gone = LEASED.octets().to_vec();
    gone.extend_from_slice(&[0; 8]);
    let ended = answer(&request, 7, &[association(&option(5, &gone))]);
    stack.receive(&ended, at_renewal, &mut frames, &mut Vec::new());
    let change = stack.take_ipv6_change().unwrap();
    assert!(!change.has(LEASED));
    assert!(change.dns.is_empty());
    assert_eq!(sent_dhcpv6(&frames.sent[0]).0, 1);
}

#[test]
fn gives_up_a_leased_address_another_host_has() {
    let (mut stack, now) = leased();
    stack.take_ipv6_change();
    let mut frames = Frames::default();
    // Another host says it has the tentative address: given up, and declined at once.
    let taken = advertisement(LEASED, PEER, ipv6::ALL_NODES);
    stack.receive(&taken, now, &mut frames, &mut Vec::new());
    assert!(!stack.slaac.as_ref().unwrap().is_tentative(LEASED));
    assert!(stack.dhcpv6.as_ref().unwrap().lease().is_none());
    let change = stack.take_ipv6_change().unwrap();
    assert!(change.dns.is_empty());
    assert!(!change.has(LEASED));
    assert_eq!(sent_dhcpv6(&frames.sent[0]).0, 9);
}

#[test]
fn ignores_what_is_not_a_servers_answer() {
    let (mut stack, solicit, now) = soliciting();
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    // From another port than a server's: not DHCPv6's.
    let (_, transaction, options) = sent_dhcpv6(&solicit);
    let mut message = vec![2];
    message.extend_from_slice(&transaction);
    message.extend(client_option(&options));
    message.extend(option(2, DUID));
    for option in grant() {
        message.extend(option);
    }
    let elsewhere = udp6(
        at(PEER_LINK_LOCAL, 9),
        at(LINK_LOCAL, dhcpv6::CLIENT_PORT),
        &message,
    );
    stack.receive(&elsewhere, now, &mut frames, &mut wakers);
    let mut corrupt = answer(&solicit, 2, &grant());
    let last = corrupt.len() - 1;
    corrupt[last] ^= 1;
    stack.receive(&corrupt, now, &mut frames, &mut wakers);
    assert!(
        frames
            .sent
            .iter()
            .all(|frame| sent_udp6(frame).1.port() != dhcpv6::CLIENT_PORT),
        "no Request"
    );
    // Without a checksum, which IPv6 does not allow.
    let mut unchecked = answer(&solicit, 2, &grant());
    let checksum = ethernet::HEADER_LENGTH + ipv6::HEADER_LENGTH + 6;
    unchecked[checksum..checksum + 2].copy_from_slice(&[0, 0]);
    stack.receive_verified(&unchecked, now, &mut frames, &mut wakers);
    assert!(
        frames
            .sent
            .iter()
            .all(|frame| sent_udp6(frame).1.port() != dhcpv6::CLIENT_PORT),
        "no Request"
    );
    // The right one is still taken, its checksum verified by the device.
    frames.sent.clear();
    stack.receive_verified(
        &answer(&solicit, 2, &grant()),
        now,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(sent_dhcpv6(&frames.sent[0]).0, 3);
}

#[test]
fn asks_only_for_other_configuration() {
    let (mut stack, now) = configured();
    let mut frames = Frames::default();
    stack.receive(
        &flagged_advertisement(0x40),
        now,
        &mut frames,
        &mut Vec::new(),
    );
    let (sent, now) = until_sent(&mut stack);
    let (kind, _, options) = sent_dhcpv6(&sent[0]);
    assert_eq!(kind, 11);
    let mut codes = Vec::new();
    let mut rest = &options[..];
    while let [a, b, c, d, more @ ..] = rest {
        codes.push(u16::from_be_bytes([*a, *b]));
        rest = &more[usize::from(u16::from_be_bytes([*c, *d]))..];
    }
    assert_eq!(codes, [1, 8, 6], "no IA_NA");
    let reply = answer(&sent[0], 7, &[option(23, &DNS.octets())]);
    stack.receive(&reply, now, &mut frames, &mut Vec::new());
    let change = stack.take_ipv6_change().unwrap();
    assert_eq!(change.dns, vec![DNS]);
    assert_eq!(change.addresses.len(), 1, "the link-local address alone");
}

#[test]
fn starts_only_for_an_autoconfigured_interface() {
    // Without the flags, or once autoconfiguration has failed: no client.
    let (mut stack, now) = configured();
    stack.receive(
        &flagged_advertisement(0),
        now,
        &mut Frames::default(),
        &mut Vec::new(),
    );
    assert!(stack.dhcpv6.is_none());
    let mut stack = Stack::new(Some(interface(None)));
    stack.start_slaac(1, 0);
    let (_, now) = advance(&mut stack);
    let probe = solicitation(Ipv6Addr::UNSPECIFIED, LINK_LOCAL, None);
    stack.receive(&probe, now, &mut Frames::default(), &mut Vec::new());
    stack.receive(
        &flagged_advertisement(0x80),
        now,
        &mut Frames::default(),
        &mut Vec::new(),
    );
    assert!(stack.dhcpv6.is_none());
}

#[test]
fn waits_for_the_link_local_address() {
    // A router answering the first solicitation, sent while the link-local address is tentative: DHCPv6 waits for it, the stack's deadlines moving on, and starts once it is taken.
    let mut stack = Stack::new(Some(interface(None)));
    stack.start_slaac(1, 0);
    stack.receive(
        &flagged_advertisement(0x80),
        0,
        &mut Frames::default(),
        &mut Vec::new(),
    );
    assert!(stack.dhcpv6.is_none());
    let mut now = 0;
    let solicit = loop {
        let (sent, at) = advance(&mut stack);
        assert!(at > now || now == 0, "time moves on: {at} after {now}");
        now = at;
        if let Some(frame) = sent
            .iter()
            .find(|frame| sent6(frame).1.next == ipv6::NEXT_UDP)
        {
            break frame.clone();
        }
    };
    assert_eq!(sent_dhcpv6(&solicit).0, 1);
    assert!(stack.ipv6().has(LINK_LOCAL));
    // Its link-local address another's: no DHCPv6, and nothing due soon (the router's neighbor entry aside).
    let mut stack = Stack::new(Some(interface(None)));
    stack.start_slaac(1, 0);
    let (_, now) = advance(&mut stack);
    stack.receive(
        &flagged_advertisement(0x80),
        now,
        &mut Frames::default(),
        &mut Vec::new(),
    );
    let probe = solicitation(Ipv6Addr::UNSPECIFIED, LINK_LOCAL, None);
    stack.receive(&probe, now, &mut Frames::default(), &mut Vec::new());
    assert!(stack.dhcpv6.is_none());
    let deadline = stack.next_deadline().unwrap();
    assert!(deadline > now + 60 * 1_000_000_000, "{deadline}");
    advance(&mut stack);
    assert!(stack.dhcpv6.is_none());
}

#[test]
fn asks_for_an_address_once_routers_say_addresses_come_from_dhcpv6() {
    let (mut stack, now) = configured();
    let mut frames = Frames::default();
    stack.receive(
        &flagged_advertisement(0x40),
        now,
        &mut frames,
        &mut Vec::new(),
    );
    assert!(!stack.dhcpv6.as_ref().unwrap().asks_for_addresses());
    // Again: the same client.
    stack.receive(
        &flagged_advertisement(0x40),
        now,
        &mut frames,
        &mut Vec::new(),
    );
    assert!(!stack.dhcpv6.as_ref().unwrap().asks_for_addresses());
    stack.receive(
        &flagged_advertisement(0xC0),
        now,
        &mut frames,
        &mut Vec::new(),
    );
    assert!(stack.dhcpv6.as_ref().unwrap().asks_for_addresses());
    let (sent, _) = until_sent(&mut stack);
    assert_eq!(sent_dhcpv6(&sent[0]).0, 1);
}

#[test]
fn declines_a_leased_address_another_host_probes_for() {
    let (mut stack, now) = leased();
    stack.take_ipv6_change();
    let mut frames = Frames::default();
    // Another host probing for it at once: neither may have it; declined.
    let probe = solicitation(Ipv6Addr::UNSPECIFIED, LEASED, None);
    stack.receive(&probe, now, &mut frames, &mut Vec::new());
    assert!(!stack.slaac.as_ref().unwrap().is_tentative(LEASED));
    assert!(stack.dhcpv6.as_ref().unwrap().lease().is_none());
    assert_eq!(sent_dhcpv6(&frames.sent[0]).0, 9);
}

#[test]
fn refuses_a_lease_of_its_link_local_address() {
    // A server that leases the address this host's link address gives it, or none at all: not requested.
    let (mut stack, solicit, now) = soliciting();
    let mut frames = Frames::default();
    for address in [LINK_LOCAL, Ipv6Addr::UNSPECIFIED] {
        let mut leased = address.octets().to_vec();
        leased.extend_from_slice(&60u32.to_be_bytes());
        leased.extend_from_slice(&60u32.to_be_bytes());
        let association = option(
            3,
            &[[0, 0, 0, 1].as_slice(), &[0; 8], &option(5, &leased)].concat(),
        );
        stack.receive(
            &answer(&solicit, 2, &[association]),
            now,
            &mut frames,
            &mut Vec::new(),
        );
    }
    assert!(frames.sent.is_empty());
    assert!(stack.ipv6().has(LINK_LOCAL));
    assert!(!stack.ipv6().has(Ipv6Addr::UNSPECIFIED));
}
