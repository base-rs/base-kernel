// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use alloc::vec;

const OURS: MacAddress = MacAddress([0x52, 0x54, 0, 0x12, 0x34, 0x56]);
const ROUTER: Ipv6Addr = Ipv6Addr::new(0xFE80, 0, 0, 0, 0, 0, 0, 1);
const HOST: Ipv6Addr = Ipv6Addr::new(0xFE80, 0, 0, 0, 0x5054, 0xFF, 0xFE12, 0x3456);

fn header(source: Ipv6Addr, destination: Ipv6Addr, hop_limit: u8, length: usize) -> ipv6::Header {
    ipv6::Header {
        payload_length: length,
        next: ipv6::NEXT_ICMP,
        hop_limit,
        source,
        destination,
    }
}

/// Parse `message`, whose checksum is filled in here, as sent from `source` to `destination` with `hop_limit`.
fn parse_from(
    source: Ipv6Addr,
    destination: Ipv6Addr,
    hop_limit: u8,
    mut message: Vec<u8>,
) -> Option<Message<'static>> {
    finish(&mut message, source, destination);
    let message: &'static [u8] = message.leak();
    parse(
        &header(source, destination, hop_limit, message.len()),
        message,
    )
}

#[test]
fn answers_echo_requests() {
    let request = parse_from(
        ROUTER,
        HOST,
        64,
        vec![ECHO_REQUEST, 0, 0, 0, 0, 1, 0, 2, b'x'],
    );
    let Some(Message::EchoRequest(request)) = request else {
        panic!("{request:?}");
    };
    let mut reply = [0; 9];
    assert_eq!(echo_reply(request, &mut reply, HOST, ROUTER), Some(9));
    assert_eq!(reply[0], ECHO_REPLY);
    assert_eq!(&reply[4..], &request[4..]);
    assert_eq!(
        parse(&header(HOST, ROUTER, 64, 9), &reply),
        None,
        "replies are not handled"
    );
    assert_eq!(echo_reply(request, &mut reply[..8], HOST, ROUTER), None);
    // A corrupt checksum, a code, or too short a request: none.
    let mut corrupt = request.to_vec();
    corrupt[8] ^= 1;
    assert_eq!(parse(&header(ROUTER, HOST, 64, 9), &corrupt), None);
    assert_eq!(
        parse_from(ROUTER, HOST, 64, vec![ECHO_REQUEST, 1, 0, 0, 0, 1, 0, 2]),
        None
    );
    assert_eq!(
        parse_from(ROUTER, HOST, 64, vec![ECHO_REQUEST, 0, 0, 0, 0, 1]),
        None
    );
    assert_eq!(
        parse(&header(ROUTER, HOST, 64, 2), &[ECHO_REQUEST, 0]),
        None
    );
}

#[test]
fn round_trips_neighbor_messages() {
    let mut message = [0; DISCOVERY_LIMIT];
    let target = HOST;
    // A solicitation, with a link-layer address to answer at.
    let length = neighbor_solicitation(
        &mut message,
        ROUTER,
        ipv6::solicited_node(target),
        target,
        Some(OURS),
    );
    assert_eq!(length, 32);
    assert_eq!(
        parse(
            &header(ROUTER, ipv6::solicited_node(target), 255, 32),
            &message[..32]
        ),
        Some(Message::NeighborSolicitation {
            target,
            source_link: Some(OURS)
        })
    );
    // A duplicate address probe, from the unspecified address, with none.
    let probe = ipv6::solicited_node(target);
    let length = neighbor_solicitation(&mut message, Ipv6Addr::UNSPECIFIED, probe, target, None);
    assert_eq!(length, 24);
    assert_eq!(
        parse(
            &header(Ipv6Addr::UNSPECIFIED, probe, 255, 24),
            &message[..24]
        ),
        Some(Message::NeighborSolicitation {
            target,
            source_link: None
        })
    );
    // An advertisement, solicited, to a unicast address.
    let length = neighbor_advertisement(&mut message, HOST, ROUTER, target, true, OURS);
    assert_eq!(length, 32);
    assert_eq!(
        parse(&header(HOST, ROUTER, 255, 32), &message[..32]),
        Some(Message::NeighborAdvertisement {
            target,
            solicited: true,
            overriding: true,
            target_link: Some(OURS)
        })
    );
    assert_eq!(message[4], 0x60, "solicited, and overriding");
    // A router solicitation, with and without a link-layer address.
    assert_eq!(
        router_solicitation(&mut message, HOST, ipv6::ALL_ROUTERS, Some(OURS)),
        16
    );
    assert_eq!(&message[8..16], &[1, 1, 0x52, 0x54, 0, 0x12, 0x34, 0x56]);
    assert_eq!(
        parse(&header(HOST, ipv6::ALL_ROUTERS, 255, 16), &message[..16]),
        None,
        "solicitations from hosts are not handled"
    );
    assert_eq!(
        router_solicitation(&mut message, Ipv6Addr::UNSPECIFIED, ipv6::ALL_ROUTERS, None),
        8
    );
}

#[test]
fn drops_invalid_neighbor_messages() {
    let solicitation = |target: Ipv6Addr, options: &[u8]| {
        let mut message = vec![NEIGHBOR_SOLICITATION, 0, 0, 0, 0, 0, 0, 0];
        message.extend_from_slice(&target.octets());
        message.extend_from_slice(options);
        message
    };
    let destination = ipv6::solicited_node(HOST);
    let valid = solicitation(HOST, &[]);
    assert!(parse_from(ROUTER, destination, 255, valid.clone()).is_some());
    // From beyond the link.
    assert_eq!(parse_from(ROUTER, destination, 254, valid.clone()), None);
    // A code.
    let mut coded = valid.clone();
    coded[1] = 1;
    assert_eq!(parse_from(ROUTER, destination, 255, coded), None);
    // Short.
    assert_eq!(
        parse_from(ROUTER, destination, 255, valid[..20].to_vec()),
        None
    );
    // A multicast target.
    assert_eq!(
        parse_from(ROUTER, destination, 255, solicitation(ipv6::ALL_NODES, &[])),
        None
    );
    // An option of length zero, or one that runs past the end.
    assert_eq!(
        parse_from(
            ROUTER,
            destination,
            255,
            solicitation(HOST, &[1, 0, 0, 0, 0, 0, 0, 0])
        ),
        None
    );
    assert_eq!(
        parse_from(
            ROUTER,
            destination,
            255,
            solicitation(HOST, &[1, 2, 0, 0, 0, 0, 0, 0])
        ),
        None
    );
    assert_eq!(
        parse_from(ROUTER, destination, 255, solicitation(HOST, &[1, 1, 0])),
        None
    );
    // A probe from the unspecified address to another than the target's solicited-node address, or naming a link-layer address.
    assert_eq!(
        parse_from(Ipv6Addr::UNSPECIFIED, ipv6::ALL_NODES, 255, valid.clone()),
        None
    );
    assert_eq!(
        parse_from(
            Ipv6Addr::UNSPECIFIED,
            destination,
            255,
            solicitation(HOST, &[1, 1, 0x52, 0x54, 0, 0x12, 0x34, 0x56])
        ),
        None
    );
    // A link-layer option of another length than Ethernet's names none.
    assert_eq!(
        parse_from(
            ROUTER,
            destination,
            255,
            solicitation(HOST, &[1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        ),
        Some(Message::NeighborSolicitation {
            target: HOST,
            source_link: None
        })
    );
    // An advertisement marked solicited, to a multicast address.
    let mut advertisement = vec![NEIGHBOR_ADVERTISEMENT, 0, 0, 0, 0x40, 0, 0, 0];
    advertisement.extend_from_slice(&HOST.octets());
    assert_eq!(
        parse_from(HOST, ipv6::ALL_NODES, 255, advertisement.clone()),
        None
    );
    advertisement[4] = 0x20;
    assert_eq!(
        parse_from(HOST, ipv6::ALL_NODES, 255, advertisement.clone()),
        Some(Message::NeighborAdvertisement {
            target: HOST,
            solicited: false,
            overriding: true,
            target_link: None
        })
    );
    // A proxy's, not overriding.
    advertisement[4] = 0;
    assert_eq!(
        parse_from(HOST, ipv6::ALL_NODES, 255, advertisement),
        Some(Message::NeighborAdvertisement {
            target: HOST,
            solicited: false,
            overriding: false,
            target_link: None
        })
    );
}

#[test]
fn reads_router_advertisements() {
    let prefix = Ipv6Addr::new(0x2001, 0xDB8, 1, 0, 0, 0, 0, 0);
    let dns = [
        Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 0x53),
        Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 0x54),
        Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 0x55),
    ];
    let mut message = vec![ROUTER_ADVERTISEMENT, 0, 0, 0, 64, 0xC0, 0x07, 0x08];
    message.extend_from_slice(&[0; 8]);
    // A link-layer address; the MTU; a prefix, on the link and for addresses; an option this host does not know; and DNS servers.
    message.extend_from_slice(&[1, 1, 2, 0, 0, 0, 0, 1]);
    message.extend_from_slice(&[5, 1, 0, 0, 0, 0, 0x05, 0xDC]);
    message.extend_from_slice(&[3, 4, 64, 0xC0]);
    message.extend_from_slice(&86_400_u32.to_be_bytes());
    message.extend_from_slice(&14_400_u32.to_be_bytes());
    message.extend_from_slice(&[0; 4]);
    message.extend_from_slice(&prefix.octets());
    message.extend_from_slice(&[200, 1, 0, 0, 0, 0, 0, 0]);
    message.extend_from_slice(&[25, 5, 0, 0]);
    message.extend_from_slice(&600_u32.to_be_bytes());
    for server in &dns[..2] {
        message.extend_from_slice(&server.octets());
    }
    // A second DNS option, with a lifetime of its own.
    message.extend_from_slice(&[25, 3, 0, 0]);
    message.extend_from_slice(&300_u32.to_be_bytes());
    message.extend_from_slice(&dns[2].octets());
    let advertisement = parse_from(ROUTER, ipv6::ALL_NODES, 255, message.clone());
    assert_eq!(
        advertisement,
        Some(Message::RouterAdvertisement(RouterAdvertisement {
            hop_limit: 64,
            managed: true,
            other: true,
            lifetime: 0x0708,
            source_link: Some(MacAddress([2, 0, 0, 0, 0, 1])),
            mtu: Some(1500),
            prefixes: vec![PrefixInformation {
                prefix: Prefix::new(prefix, 64),
                on_link: true,
                autonomous: true,
                valid: 86_400,
                preferred: 14_400,
            }],
            dns: vec![(dns[0], 600), (dns[1], 600), (dns[2], 300)],
        }))
    );
    // Not from a link-local address: not from a router on this link.
    let global = Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 1);
    assert_eq!(
        parse_from(global, ipv6::ALL_NODES, 255, message.clone()),
        None
    );
    // Too short, or with a malformed option.
    assert_eq!(
        parse_from(ROUTER, ipv6::ALL_NODES, 255, message[..12].to_vec()),
        None
    );
    let mut malformed = message[..16].to_vec();
    malformed.extend_from_slice(&[5, 0, 0, 0]);
    assert_eq!(parse_from(ROUTER, ipv6::ALL_NODES, 255, malformed), None);
    // Options of the wrong sizes, and a prefix longer than an address, are skipped.
    let mut odd = message[..16].to_vec();
    odd.extend_from_slice(&[5, 2]);
    odd.extend_from_slice(&[0; 14]);
    odd.extend_from_slice(&[25, 1, 0, 0, 0, 0, 0, 0]);
    odd.extend_from_slice(&[3, 4, 129, 0xC0]);
    odd.extend_from_slice(&[0; 28]);
    assert_eq!(
        parse_from(ROUTER, ipv6::ALL_NODES, 255, odd),
        Some(Message::RouterAdvertisement(RouterAdvertisement {
            hop_limit: 64,
            managed: true,
            other: true,
            lifetime: 0x0708,
            ..RouterAdvertisement::default()
        }))
    );
    // Other kinds, such as a redirect, are not handled.
    assert_eq!(
        parse_from(ROUTER, HOST, 255, vec![137, 0, 0, 0, 0, 0, 0, 0]),
        None
    );
}

/// A port unreachable message from `ROUTER` to `HOST`, quoting a UDP datagram from `HOST` port 5000 to `ROUTER` port 53, with `change` applied to the quoted packet.
fn refusal(change: impl FnOnce(&mut Vec<u8>)) -> Option<Message<'static>> {
    let mut quoted = vec![0; ipv6::HEADER_LENGTH];
    ipv6::Header {
        payload_length: udp::HEADER_LENGTH,
        next: ipv6::NEXT_UDP,
        hop_limit: 64,
        source: HOST,
        destination: ROUTER,
    }
    .write(&mut quoted);
    quoted.extend_from_slice(&[0x13, 0x88, 0, 53, 0, 8, 0, 0]);
    change(&mut quoted);
    let mut message = vec![PORT_UNREACHABLE[0], PORT_UNREACHABLE[1], 0, 0, 0, 0, 0, 0];
    message.extend_from_slice(&quoted);
    parse_from(ROUTER, HOST, 64, message)
}

#[test]
fn reads_the_datagram_a_closed_port_refused() {
    assert_eq!(
        refusal(|_| {}),
        Some(Message::PortUnreachable {
            local: SocketAddrV6::new(HOST, 5000, 0, 0),
            peer: SocketAddrV6::new(ROUTER, 53, 0, 0),
        })
    );
    // Quoting a TCP segment, something not IPv6, or too little to hold the UDP header.
    assert_eq!(refusal(|quoted| quoted[6] = ipv6::NEXT_TCP), None);
    assert_eq!(refusal(|quoted| quoted[0] = 0x45), None);
    assert_eq!(
        refusal(|quoted| quoted.truncate(ipv6::HEADER_LENGTH + 4)),
        None
    );
}
