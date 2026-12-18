// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use alloc::vec;

const MAC: MacAddress = MacAddress([0x52, 0x54, 0, 0x12, 0x34, 0x56]);
const SERVER: Address = Address([10, 0, 2, 2]);
const OFFERED: Address = Address([10, 0, 2, 15]);
const UNSPECIFIED: Address = Address([0; 4]);

/// A server's reply to `client`'s current transaction, with `options` after the message type.
fn reply(client: &Client, kind: u8, options: &[(u8, &[u8])]) -> Vec<u8> {
    let mut message = vec![0; FIXED_LENGTH];
    message[0] = BOOT_REPLY;
    message[1] = ETHERNET;
    message[2] = 6;
    message[4..8].copy_from_slice(&client.transaction.to_be_bytes());
    message[16..20].copy_from_slice(&OFFERED.0);
    message[28..34].copy_from_slice(&MAC.0);
    message.extend_from_slice(&MAGIC);
    message.extend_from_slice(&[OPTION_MESSAGE_TYPE, 1, kind]);
    for (code, value) in options {
        message.extend_from_slice(&[*code, value.len() as u8]);
        message.extend_from_slice(value);
    }
    message.push(OPTION_END);
    message
}

/// The usual options of an offer or acknowledgment.
fn granted(client: &Client, kind: u8) -> Vec<u8> {
    reply(
        client,
        kind,
        &[
            (OPTION_SERVER, &SERVER.0),
            (OPTION_SUBNET_MASK, &[255, 255, 255, 0]),
            (OPTION_ROUTER, &SERVER.0),
            (OPTION_DNS, &[10, 0, 2, 3]),
            (OPTION_LEASE_TIME, &86_400u32.to_be_bytes()),
            // A domain name, which the client does not use.
            (15, b"example.test"),
        ],
    )
}

/// The options of a message the client sent, by code.
fn options(payload: &[u8]) -> Vec<(u8, Vec<u8>)> {
    assert_eq!(payload[FIXED_LENGTH..FIXED_LENGTH + 4], MAGIC);
    let mut options = Vec::new();
    let mut rest = &payload[FIXED_LENGTH + 4..];
    while let [code, length, tail @ ..] = rest {
        if *code == OPTION_END {
            break;
        }
        options.push((*code, tail[..usize::from(*length)].to_vec()));
        rest = &tail[usize::from(*length)..];
    }
    options
}

fn option(payload: &[u8], code: u8) -> Option<Vec<u8>> {
    options(payload)
        .into_iter()
        .find_map(|(found, value)| (found == code).then_some(value))
}

fn kind(payload: &[u8]) -> u8 {
    option(payload, OPTION_MESSAGE_TYPE).unwrap()[0]
}

fn flags(payload: &[u8]) -> u16 {
    u16::from_be_bytes([payload[10], payload[11]])
}

/// A client holding the usual lease, granted at time 0.
fn bound() -> Client {
    let mut client = Client::new(MAC, 7, 0);
    client.transmission(0).unwrap();
    client.receive(&granted(&client, OFFER), 0);
    client.transmission(0).unwrap();
    assert!(matches!(
        client.receive(&granted(&client, ACK), 0),
        Some(Event::Configured(_))
    ));
    client
}

#[test]
fn acquires_a_lease() {
    let mut client = Client::new(MAC, 7, 0);
    assert_eq!(client.next_deadline(), 0);
    let discover = client.transmission(0).unwrap();
    assert_eq!(
        (discover.source, discover.destination),
        (UNSPECIFIED, Address::BROADCAST)
    );
    assert_eq!(kind(&discover.payload), DISCOVER);
    assert_eq!(flags(&discover.payload), FLAG_BROADCAST);
    assert_eq!(discover.payload[28..34], MAC.0);
    assert!(discover.payload.len() >= MINIMUM_LENGTH);
    assert_eq!(
        option(&discover.payload, OPTION_CLIENT_IDENTIFIER).unwrap(),
        [ETHERNET, 0x52, 0x54, 0, 0x12, 0x34, 0x56]
    );
    assert_eq!(
        option(&discover.payload, OPTION_MAXIMUM_SIZE).unwrap(),
        [5, 0xc0]
    );
    assert!(client.transmission(0).is_none(), "nothing more is due");
    assert_eq!(client.receive(&granted(&client, OFFER), 1), None);
    let request = client.transmission(1).unwrap();
    assert_eq!(kind(&request.payload), REQUEST);
    assert_eq!(request.destination, Address::BROADCAST);
    assert_eq!(
        request.payload[4..8],
        discover.payload[4..8],
        "the same transaction"
    );
    assert_eq!(
        option(&request.payload, OPTION_REQUESTED_ADDRESS).unwrap(),
        OFFERED.0
    );
    assert_eq!(option(&request.payload, OPTION_SERVER).unwrap(), SERVER.0);
    let lease = Lease {
        address: Cidr {
            address: OFFERED,
            prefix: 24,
        },
        router: Some(SERVER),
        dns: vec![Address([10, 0, 2, 3])],
        mtu: None,
        server: SERVER,
        seconds: 86_400,
    };
    assert_eq!(
        client.receive(&granted(&client, ACK), 2),
        Some(Event::Configured(lease.clone()))
    );
    assert_eq!(client.lease(), Some(&lease));
    assert_eq!(
        client.next_deadline(),
        2 + 43_200 * SECOND,
        "renewal at half the lease"
    );
    assert!(client.transmission(3).is_none());
}

#[test]
fn retransmits_with_randomized_exponential_backoff() {
    let mut client = Client::new(MAC, 99, 0);
    let mut now = 0;
    for expected in [4, 8, 16, 32, 64, 64] {
        client.transmission(now).unwrap();
        let wait = client.next_deadline() - now;
        assert!(
            (expected - 1) * SECOND <= wait && wait < (expected + 1) * SECOND,
            "{wait} for {expected}"
        );
        now += wait;
    }
    let late = client.transmission(now).unwrap();
    assert_eq!(
        u16::from_be_bytes([late.payload[8], late.payload[9]]),
        (now / SECOND) as u16,
        "seconds since it began"
    );
}

#[test]
fn ignores_replies_that_are_not_its_own() {
    let mut client = Client::new(MAC, 7, 0);
    client.transmission(0).unwrap();
    let offer = granted(&client, OFFER);
    let mut other_transaction = offer.clone();
    other_transaction[4] ^= 1;
    let mut other_client = offer.clone();
    other_client[33] ^= 1;
    let mut request = offer.clone();
    request[0] = BOOT_REQUEST;
    let mut token_ring = offer.clone();
    token_ring[1] = 6;
    let mut long_addresses = offer.clone();
    long_addresses[2] = 16;
    let mut no_cookie = offer.clone();
    no_cookie[FIXED_LENGTH] = 0;
    let truncated_option = {
        let mut message = offer[..FIXED_LENGTH + 4].to_vec();
        message.extend_from_slice(&[OPTION_MESSAGE_TYPE, 1, OFFER, OPTION_SERVER, 4, 10, 0]);
        message
    };
    let no_type = reply(&client, 0, &[(OPTION_SERVER, &SERVER.0)]);
    let empty_type = {
        let mut message = offer[..FIXED_LENGTH + 4].to_vec();
        message.extend_from_slice(&[OPTION_MESSAGE_TYPE, 0, OPTION_END]);
        message
    };
    let length_missing = {
        let mut message = offer[..FIXED_LENGTH + 4].to_vec();
        message.push(OPTION_SERVER);
        message
    };
    for message in [
        &other_transaction,
        &other_client,
        &request,
        &token_ring,
        &long_addresses,
        &no_cookie,
        &truncated_option,
        &no_type,
        &empty_type,
        &length_missing,
        &offer[..100].to_vec(),
        // An acknowledgment where an offer is awaited.
        &granted(&client, ACK),
    ] {
        assert_eq!(client.receive(message, 1), None);
        assert!(client.transmission(1).is_none(), "still discovering");
    }
    // An offer without the server's identifier, or of an address it cannot use.
    assert_eq!(client.receive(&reply(&client, OFFER, &[]), 1), None);
    let mut loopback = granted(&client, OFFER);
    loopback[16..20].copy_from_slice(&[127, 0, 0, 1]);
    assert_eq!(client.receive(&loopback, 1), None);
    assert!(client.transmission(1).is_none());
    // Padding is skipped.
    let padded = {
        let mut message = offer[..FIXED_LENGTH + 4].to_vec();
        message.extend_from_slice(&[
            OPTION_PAD,
            OPTION_PAD,
            OPTION_MESSAGE_TYPE,
            1,
            OFFER,
            OPTION_PAD,
        ]);
        message.extend_from_slice(&[OPTION_SERVER, 4, 10, 0, 2, 2, OPTION_END]);
        message
    };
    client.receive(&padded, 1);
    assert_eq!(kind(&client.transmission(1).unwrap().payload), REQUEST);
}

#[test]
fn starts_over_when_requests_go_unanswered_or_are_refused() {
    let mut client = Client::new(MAC, 7, 0);
    client.transmission(0).unwrap();
    client.receive(&granted(&client, OFFER), 0);
    let mut now = 0;
    for _ in 0..REQUEST_ATTEMPTS {
        assert_eq!(kind(&client.transmission(now).unwrap().payload), REQUEST);
        now = client.next_deadline();
    }
    let again = client.transmission(now).unwrap();
    assert_eq!(kind(&again.payload), DISCOVER);
    // Refused by the server that offered it, not by another.
    client.receive(&granted(&client, OFFER), now);
    client.transmission(now).unwrap();
    let mut other = reply(&client, NAK, &[(OPTION_SERVER, &[10, 0, 2, 9])]);
    assert_eq!(client.receive(&other, now), None);
    assert!(client.transmission(now).is_none());
    other = reply(&client, NAK, &[(OPTION_SERVER, &SERVER.0)]);
    assert_eq!(client.receive(&other, now), None);
    assert_eq!(kind(&client.transmission(now).unwrap().payload), DISCOVER);
}

#[test]
fn takes_an_acknowledgment_only_from_the_server_requested() {
    let mut client = Client::new(MAC, 7, 0);
    client.transmission(0).unwrap();
    client.receive(&granted(&client, OFFER), 0);
    client.transmission(0).unwrap();
    let other = reply(&client, ACK, &[(OPTION_SERVER, &[10, 0, 2, 9])]);
    assert_eq!(client.receive(&other, 0), None);
    // One that names no server is taken as the requested server's, as is its lease without a lease time.
    let anonymous = reply(&client, ACK, &[(OPTION_SUBNET_MASK, &[255, 255, 0, 0])]);
    let Some(Event::Configured(lease)) = client.receive(&anonymous, 0) else {
        panic!("not configured");
    };
    assert_eq!(
        (lease.server, lease.address.prefix, lease.seconds),
        (SERVER, 16, INFINITE)
    );
    assert_eq!(
        client.next_deadline(),
        u64::MAX,
        "a lease for ever is never renewed"
    );
}

#[test]
fn renews_from_the_server_then_rebinds_from_any_then_gives_up() {
    let mut client = bound();
    let renew = 43_200 * SECOND;
    assert_eq!(client.poll(renew - 1), None);
    assert!(client.transmission(renew - 1).is_none());
    assert_eq!(client.poll(renew), None);
    let request = client.transmission(renew).unwrap();
    assert_eq!((request.source, request.destination), (OFFERED, SERVER));
    assert_eq!(kind(&request.payload), REQUEST);
    assert_eq!(flags(&request.payload), 0, "it can receive unicast");
    assert_eq!(request.payload[12..16], OFFERED.0, "ciaddr");
    assert_eq!(option(&request.payload, OPTION_REQUESTED_ADDRESS), None);
    assert_eq!(option(&request.payload, OPTION_SERVER), None);
    // Retried at half the time to T2.
    let rebind = 75_600 * SECOND;
    assert_eq!(client.next_deadline(), renew + (rebind - renew) / 2);
    // Each wait halves the time left, down to a minute, until T2.
    let mut sent = 1;
    while client.next_deadline() < rebind {
        let at = client.next_deadline();
        client.poll(at);
        client.transmission(at).unwrap();
        sent += 1;
    }
    assert_eq!(client.next_deadline(), rebind);
    assert!((5..20).contains(&sent), "{sent} requests while renewing");
    client.poll(rebind);
    let rebinding = client.transmission(rebind).unwrap();
    assert_eq!(
        (rebinding.source, rebinding.destination),
        (OFFERED, Address::BROADCAST)
    );
    let expiry = 86_400 * SECOND;
    // Each wait halves the time left, but is at least a minute, until the lease expires.
    let mut at = rebind;
    while client.next_deadline() < expiry {
        let next = client.next_deadline();
        assert!(next - at >= RENEWAL_RETRY, "{} s", (next - at) / SECOND);
        client.poll(next);
        client.transmission(next).unwrap();
        at = next;
    }
    assert_eq!(client.next_deadline(), expiry);
    assert!(expiry - at < RENEWAL_RETRY);
    assert_eq!(client.poll(expiry), Some(Event::Lost));
    assert_eq!(client.lease(), None);
    assert_eq!(
        kind(&client.transmission(expiry).unwrap().payload),
        DISCOVER
    );
}

#[test]
fn renews_with_an_acknowledgment_and_loses_the_lease_to_a_refusal() {
    let mut client = bound();
    let renew = 43_200 * SECOND;
    client.poll(renew);
    client.transmission(renew).unwrap();
    // The server shortens the lease and sets T1 and T2, out of order.
    let renewed = reply(
        &client,
        ACK,
        &[
            (OPTION_LEASE_TIME, &3_600u32.to_be_bytes()),
            (OPTION_RENEWAL_TIME, &3_000u32.to_be_bytes()),
            (OPTION_REBINDING_TIME, &2_000u32.to_be_bytes()),
            (OPTION_SUBNET_MASK, &[255, 0, 255, 0]),
            (OPTION_ROUTER, &[0, 0, 0, 0]),
            (
                OPTION_DNS,
                &[1, 1, 1, 1, 0, 0, 0, 0, 8, 8, 8, 8, 9, 9, 9, 9, 7, 7, 7, 7],
            ),
        ],
    );
    let Some(Event::Configured(lease)) = client.receive(&renewed, renew) else {
        panic!("not renewed");
    };
    assert_eq!(lease.server, SERVER, "the renewed lease's server");
    assert_eq!(
        lease.address.prefix, 8,
        "a mask with gaps is replaced by the class's"
    );
    assert_eq!(lease.router, None);
    assert_eq!(
        lease.dns,
        [Address([1, 1, 1, 1]), Address([8, 8, 8, 8])],
        "the first three, without the unspecified one"
    );
    assert_eq!(
        client.next_deadline(),
        renew + 2_000 * SECOND,
        "T1 no later than T2"
    );
    client.poll(renew + 2_000 * SECOND);
    client.transmission(renew + 2_000 * SECOND).unwrap();
    client.poll(renew + 2_000 * SECOND);
    let refusal = reply(&client, NAK, &[]);
    assert_eq!(
        client.receive(&refusal, renew + 2_001 * SECOND),
        Some(Event::Lost)
    );
    assert_eq!(client.lease(), None);
    assert_eq!(
        kind(&client.transmission(renew + 2_001 * SECOND).unwrap().payload),
        DISCOVER
    );
}

#[test]
fn rebinds_with_an_acknowledgment() {
    let mut client = bound();
    client.poll(43_200 * SECOND);
    client.poll(75_600 * SECOND);
    client.transmission(75_600 * SECOND).unwrap();
    assert!(matches!(
        client.receive(&granted(&client, ACK), 75_600 * SECOND),
        Some(Event::Configured(_))
    ));
    assert_eq!(client.next_deadline(), 75_600 * SECOND + 43_200 * SECOND);
}

#[test]
fn refuses_an_acknowledgment_of_an_unusable_address() {
    let unusable = |client: &Client| {
        let mut message = granted(client, ACK);
        message[16..20].copy_from_slice(&[0, 0, 0, 0]);
        message
    };
    let mut client = Client::new(MAC, 7, 0);
    client.transmission(0).unwrap();
    client.receive(&granted(&client, OFFER), 0);
    client.transmission(0).unwrap();
    assert_eq!(client.receive(&unusable(&client), 0), None);
    assert_eq!(client.lease(), None);
    let mut client = bound();
    client.poll(43_200 * SECOND);
    client.transmission(43_200 * SECOND).unwrap();
    assert_eq!(client.receive(&unusable(&client), 43_200 * SECOND), None);
    assert!(
        client.lease().is_some(),
        "the lease stands until it expires"
    );
}

#[test]
fn holds_a_lease_for_a_minute_at_least() {
    let mut client = Client::new(MAC, 7, 0);
    client.transmission(0).unwrap();
    client.receive(&granted(&client, OFFER), 0);
    client.transmission(0).unwrap();
    let fleeting = reply(
        &client,
        ACK,
        &[
            (OPTION_SERVER, &SERVER.0),
            (OPTION_LEASE_TIME, &0u32.to_be_bytes()),
        ],
    );
    let Some(Event::Configured(lease)) = client.receive(&fleeting, 0) else {
        panic!("not configured");
    };
    assert_eq!(lease.seconds, MINIMUM_LEASE);
    assert_eq!(client.next_deadline(), 30 * SECOND);
    // Nor do a server's zero renewal and rebinding times send it straight back to asking.
    client.poll(30 * SECOND);
    client.transmission(30 * SECOND).unwrap();
    let hasty = reply(
        &client,
        ACK,
        &[
            (OPTION_LEASE_TIME, &3_600u32.to_be_bytes()),
            (OPTION_RENEWAL_TIME, &0u32.to_be_bytes()),
            (OPTION_REBINDING_TIME, &0u32.to_be_bytes()),
        ],
    );
    client.receive(&hasty, 30 * SECOND);
    assert_eq!(client.next_deadline(), 60 * SECOND);
    assert!(client.transmission(30 * SECOND).is_none());
    client.poll(60 * SECOND);
    assert!(
        client.transmission(60 * SECOND).is_some(),
        "renewing, a renewal's wait later"
    );
    assert_eq!(
        client.next_deadline(),
        60 * SECOND,
        "and rebinding at once, at the earliest T2"
    );
}

#[test]
fn takes_a_classful_prefix_without_a_subnet_mask() {
    for (first, prefix) in [(10, 8), (172, 16), (192, 24)] {
        let reply = Reply {
            kind: ACK,
            your_address: Address([first, 0, 2, 15]),
            ..Reply::default()
        };
        assert_eq!(reply.lease(SERVER).unwrap().address.prefix, prefix);
    }
    assert_eq!(prefix(Address([255, 255, 255, 255])), Some(32));
    assert_eq!(prefix(Address([0, 0, 0, 0])), Some(0));
}

#[test]
fn asks_for_and_takes_the_mtu() {
    let mut client = Client::new(MAC, 7, 0);
    let discover = client.transmission(0).unwrap();
    let parameters = option(&discover.payload, OPTION_PARAMETERS).unwrap();
    assert!(parameters.contains(&OPTION_MTU));
    // As GCP gives it; more than the stack's, held to it; less than 576, or malformed, not believed.
    for (value, mtu) in [
        (&1460u16.to_be_bytes()[..], Some(1460)),
        (&9000u16.to_be_bytes(), Some(1500)),
        (&575u16.to_be_bytes(), None),
        (&576u16.to_be_bytes(), Some(576)),
        (&[5], None),
    ] {
        let message = reply(&client, ACK, &[(OPTION_MTU, value)]);
        let parsed = Reply::parse(&message).unwrap();
        assert_eq!(parsed.lease(SERVER).unwrap().mtu, mtu, "{value:?}");
    }
}
