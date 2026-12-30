// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Configuring the interface by DHCP.

use super::*;
use crate::dhcp::{CLIENT_PORT, Lease, SERVER_PORT};

const SERVER: Address = Address([10, 0, 2, 2]);
const OFFERED: Address = Address([10, 0, 2, 15]);
const SECOND: u64 = 1_000_000_000;

/// A stack whose interface DHCP configures, started at time 0.
fn configuring() -> Stack {
    let mut stack = Stack::new(Some(interface(None)));
    stack.start_dhcp(42, 0);
    stack
}

/// The DHCP message in a frame the stack sent, which must be a broadcast or go to `mac`, with its addresses.
fn sent_dhcp(frame: &[u8]) -> (MacAddress, Address, Address, Vec<u8>) {
    let (mac, header) = sent_ipv4(frame);
    assert_eq!(header.protocol, ipv4::PROTOCOL_UDP);
    let packet = &frame[ethernet::HEADER_LENGTH..];
    let (udp, data) = udp::Header::parse(
        v4(header.source),
        v4(header.destination),
        &packet[header.header_length..],
    )
    .unwrap();
    assert_eq!(
        (udp.source_port, udp.destination_port),
        (CLIENT_PORT, SERVER_PORT)
    );
    (mac, header.source, header.destination, data.to_vec())
}

fn message_type(message: &[u8]) -> u8 {
    // The client writes the message type first among the options, after the magic cookie.
    assert_eq!(message[240], 53);
    message[242]
}

/// A server's reply of `kind` to `request`, granting the usual lease.
fn reply(request: &[u8], kind: u8) -> Vec<u8> {
    let mut message = vec![0; 240];
    message[0] = 2;
    message[1] = 1;
    message[2] = 6;
    message[4..8].copy_from_slice(&request[4..8]);
    message[16..20].copy_from_slice(&OFFERED.0);
    message[28..34].copy_from_slice(&request[28..34]);
    message[236..240].copy_from_slice(&[99, 130, 83, 99]);
    message.extend_from_slice(&[53, 1, kind, 54, 4]);
    message.extend_from_slice(&SERVER.0);
    message.extend_from_slice(&[1, 4, 255, 255, 255, 0, 3, 4]);
    message.extend_from_slice(&SERVER.0);
    message.extend_from_slice(&[6, 4, 10, 0, 2, 3, 51, 4]);
    message.extend_from_slice(&3_600u32.to_be_bytes());
    message.push(255);
    message
}

/// A frame from the server to `destination`, on the DHCP ports.
fn from_server(destination: Address, message: &[u8]) -> Vec<u8> {
    let mut frame = vec![0; ethernet::HEADER_LENGTH + PAYLOAD_OFFSET + message.len()];
    ethernet::Header {
        destination: if destination == Address::BROADCAST {
            MacAddress::BROADCAST
        } else {
            OURS
        },
        source: ROUTER,
        kind: ethernet::TYPE_IPV4,
    }
    .write(&mut frame);
    write_udp_packet(
        &mut frame[ethernet::HEADER_LENGTH..],
        socket_address(SERVER, SERVER_PORT),
        socket_address(destination, CLIENT_PORT),
        &[message],
        false,
    );
    frame
}

fn lease() -> Lease {
    Lease {
        address: Cidr {
            address: OFFERED,
            prefix: 24,
        },
        router: Some(SERVER),
        dns: vec![Address([10, 0, 2, 3])],
        mtu: None,
        server: SERVER,
        seconds: 3_600,
    }
}

/// A stack bound to the usual lease, granted at time 0, with the frames it sent.
fn leased() -> (Stack, Frames) {
    let mut stack = configuring();
    let mut frames = Frames::default();
    stack.poll(0, &mut frames);
    let (_, _, _, discover) = sent_dhcp(&frames.sent[0]);
    // An offer sent to the offered address reaches a client that has none yet.
    stack.receive(
        &from_server(OFFERED, &reply(&discover, 2)),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    let (_, _, _, request) = sent_dhcp(&frames.sent[1]);
    stack.receive(
        &from_server(Address::BROADCAST, &reply(&request, 5)),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    (stack, frames)
}

#[test]
fn acquires_its_address_by_broadcast() {
    let mut stack = configuring();
    let unconfigured = stack.interface().unwrap();
    assert!(!unconfigured.is_configured());
    assert_eq!(unconfigured.gateway, None);
    assert_eq!(stack.next_deadline(), Some(0));
    let mut frames = Frames::default();
    stack.poll(0, &mut frames);
    let (mac, source, destination, discover) = sent_dhcp(&frames.sent[0]);
    assert_eq!(
        (mac, source, destination),
        (MacAddress::BROADCAST, Address([0; 4]), Address::BROADCAST)
    );
    assert_eq!(message_type(&discover), 1);
    assert_eq!(stack.take_lease_change(), None);
    stack.receive(
        &from_server(Address::BROADCAST, &reply(&discover, 2)),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    let (mac, _, _, request) = sent_dhcp(&frames.sent[1]);
    assert_eq!(mac, MacAddress::BROADCAST);
    assert_eq!(message_type(&request), 3, "requested at once");
    // As a device that verified its checksum delivers it.
    stack.receive_verified(
        &from_server(Address::BROADCAST, &reply(&request, 5)),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert!(stack.has_configuration_change());
    assert_eq!(stack.take_lease_change(), Some(Some(lease())));
    assert_eq!(stack.take_lease_change(), None);
    let configured = stack.interface().unwrap();
    assert_eq!(
        (configured.address, configured.gateway),
        (lease().address, Some(SERVER))
    );
    assert_eq!(
        stack.next_deadline(),
        Some(1_800 * SECOND),
        "renewal at half the lease"
    );
}

#[test]
fn reaches_only_broadcast_until_it_has_an_address() {
    let mut stack = configuring();
    let mut frames = Frames::default();
    stack.poll(0, &mut frames);
    let sent = frames.sent.len();
    // No unicast, by UDP or TCP.
    let (socket, _) = bound(&mut stack, socket_address(Address([0; 4]), 5000));
    assert_eq!(
        stack.send_udp(
            socket,
            Some(socket_address(SERVER, 7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::Unreachable)
    );
    let client = stack.tcp_open();
    assert_eq!(
        stack.tcp_connect(client, socket_address(SERVER, 80), 0, &mut frames),
        Err(Error::Unreachable)
    );
    // A request for the unspecified address is not answered.
    stack.receive(
        &arp_frame(
            true,
            (PEER, PEER_ADDRESS),
            Address([0; 4]),
            MacAddress::BROADCAST,
        ),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(frames.sent.len(), sent);
    // Broadcasts still go, and arrive.
    assert_eq!(
        stack.send_udp(
            socket,
            Some(socket_address(Address::BROADCAST, 7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Ok(1)
    );
    assert_eq!(
        sent_ipv4(frames.sent.last().unwrap()).1.source,
        Address([0; 4])
    );
    let mut broadcast = from_server(Address::BROADCAST, b"hello");
    // To another port than DHCP's, it is an ordinary datagram.
    broadcast[ethernet::HEADER_LENGTH + 22..ethernet::HEADER_LENGTH + 24]
        .copy_from_slice(&5000u16.to_be_bytes());
    broadcast[ethernet::HEADER_LENGTH + 26..ethernet::HEADER_LENGTH + 28].fill(0);
    stack.receive(&broadcast, 0, &mut frames, &mut Vec::new());
    assert_eq!(
        stack.take_received(socket).unwrap().unwrap().payload,
        b"hello"
    );
}

#[test]
fn ignores_what_is_not_a_reply_for_it() {
    let mut stack = configuring();
    let mut frames = Frames::default();
    stack.poll(0, &mut frames);
    let (_, _, _, discover) = sent_dhcp(&frames.sent[0]);
    let sent = frames.sent.len();
    // A reply with a bad checksum, or not to its transaction.
    let mut corrupt = from_server(Address::BROADCAST, &reply(&discover, 2));
    *corrupt.last_mut().unwrap() ^= 1;
    stack.receive(&corrupt, 0, &mut frames, &mut Vec::new());
    let mut other = reply(&discover, 2);
    other[4] ^= 1;
    stack.receive(
        &from_server(Address::BROADCAST, &other),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(frames.sent.len(), sent);
    assert!(!stack.interface().unwrap().is_configured());
    // Once leased, DHCP's port takes only what is for this host.
    let (mut stack, mut frames) = leased();
    let sent = frames.sent.len();
    stack.receive(
        &from_server(Address([10, 0, 2, 99]), &reply(&discover, 5)),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(frames.sent.len(), sent);
}

#[test]
fn renews_from_the_server_and_gives_up_its_address_when_refused() {
    let (mut stack, mut frames) = leased();
    stack.take_lease_change();
    let renewal = 1_800 * SECOND;
    let sent = frames.sent.len();
    stack.poll(renewal, &mut frames);
    // The server's link address is not known yet: the request waits for it.
    let asked = sent_arp(&frames.sent[sent]);
    assert_eq!(
        (asked.sender_address, asked.target_address),
        (OFFERED, SERVER)
    );
    stack.receive(
        &arp_frame(false, (ROUTER, SERVER), OFFERED, OURS),
        renewal,
        &mut frames,
        &mut Vec::new(),
    );
    let (mac, source, destination, request) = sent_dhcp(frames.sent.last().unwrap());
    assert_eq!((mac, source, destination), (ROUTER, OFFERED, SERVER));
    assert_eq!(message_type(&request), 3);
    // Renewed, the configuration is the same, and reported again.
    stack.receive(
        &from_server(OFFERED, &reply(&request, 5)),
        renewal,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(stack.take_lease_change(), Some(Some(lease())));
    let renewal = renewal + 1_800 * SECOND;
    stack.poll(renewal, &mut frames);
    let (_, _, _, request) = sent_dhcp(frames.sent.last().unwrap());
    stack.receive(
        &from_server(OFFERED, &reply(&request, 6)),
        renewal,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(stack.take_lease_change(), Some(None));
    assert!(!stack.interface().unwrap().is_configured());
    assert_eq!(stack.interface().unwrap().gateway, None);
    // Discovering again, at once.
    let (_, _, _, discover) = sent_dhcp(frames.sent.last().unwrap());
    assert_eq!(message_type(&discover), 1);
}

#[test]
fn applies_another_shards_lease() {
    let mut stack = Stack::new(Some(interface(Some(GATEWAY))));
    stack.configure(None);
    assert!(!stack.interface().unwrap().is_configured());
    assert_eq!(stack.interface().unwrap().gateway, None);
    stack.configure(Some(&lease()));
    assert_eq!(stack.interface().unwrap().address, lease().address);
    assert_eq!(stack.interface().unwrap().gateway, Some(SERVER));
    assert_eq!(
        stack.take_lease_change(),
        None,
        "only the stack running DHCP reports changes"
    );
    assert_eq!(stack.next_deadline(), None);
}

#[test]
fn sends_within_the_leases_mtu() {
    let mut stack = Stack::new(Some(interface(Some(GATEWAY))));
    let peer = Address([10, 0, 2, 99]);
    // GCP's MTU: TCP's segments, and UDP's datagrams, within it.
    stack.configure(Some(&Lease {
        mtu: Some(1460),
        ..lease()
    }));
    assert_eq!(stack.interface().unwrap().mtu, 1460);
    assert_eq!(stack.segment_limit(v4(peer)), 1420);
    let sender = stack.open_udp();
    let mut frames = Frames::default();
    let mut send = |length: usize| {
        stack.send_udp(
            sender,
            Some(socket_address(peer, 7)),
            &[&vec![0; length]],
            false,
            0,
            &mut frames,
            &mut Vec::new(),
        )
    };
    assert_eq!(send(1433), Err(Error::MessageTooLong));
    assert_eq!(send(1432), Ok(1432));
    // Without one, or the lease lost, the stack's.
    stack.configure(Some(&lease()));
    assert_eq!(stack.segment_limit(v4(peer)), SEGMENT_LIMIT);
    stack.configure(Some(&Lease {
        mtu: Some(1460),
        ..lease()
    }));
    stack.configure(None);
    assert_eq!(stack.interface().unwrap().mtu, crate::MTU);
}
