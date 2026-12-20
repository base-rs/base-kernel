// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use alloc::vec;
use core::net::Ipv4Addr;

const MAC: MacAddress = MacAddress([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]);
const SERVER: &[u8] = &[0, 3, 0, 1, 2, 2, 2, 2, 2, 2];
const OTHER: &[u8] = &[0, 3, 0, 1, 9, 9, 9, 9, 9, 9];
const LEASED: Ipv6Addr = Ipv6Addr::new(0x2600, 0x1900, 0x4000, 0, 0, 1, 0, 2);
const OTHER_ADDRESS: Ipv6Addr = Ipv6Addr::new(0x2600, 0x1900, 0x4000, 0, 0, 1, 0, 3);
const DNS: Ipv6Addr = Ipv6Addr::new(0xFD20, 0xCE, 0, 0, 0, 0, 0, 0x254);

fn option(code: u16, data: &[u8]) -> Vec<u8> {
    let mut bytes = code.to_be_bytes().to_vec();
    bytes.extend_from_slice(&(data.len() as u16).to_be_bytes());
    bytes.extend_from_slice(data);
    bytes
}

/// An IAADDR of `address`, preferred and valid for so many seconds, with `inner` options.
fn address(address: Ipv6Addr, preferred: u32, valid: u32, inner: &[u8]) -> Vec<u8> {
    let mut data = address.octets().to_vec();
    data.extend_from_slice(&preferred.to_be_bytes());
    data.extend_from_slice(&valid.to_be_bytes());
    data.extend_from_slice(inner);
    option(OPTION_ADDRESS, &data)
}

/// An IA_NA of `iaid` with T1, T2 and `inner` options.
fn association(iaid: u32, renewal: u32, rebinding: u32, inner: &[u8]) -> Vec<u8> {
    let mut data = iaid.to_be_bytes().to_vec();
    data.extend_from_slice(&renewal.to_be_bytes());
    data.extend_from_slice(&rebinding.to_be_bytes());
    data.extend_from_slice(inner);
    option(OPTION_IA_NA, &data)
}

/// A server's message of `kind` in the exchange `request` began, from `server`, with `options` after the identifiers.
fn answer(request: &[u8], kind: u8, server: &[u8], options: &[Vec<u8>]) -> Vec<u8> {
    let mut message = vec![kind];
    message.extend_from_slice(&request[1..4]);
    message.extend(option(OPTION_CLIENT, &client_id(request)));
    message.extend(option(OPTION_SERVER, server));
    for option in options {
        message.extend_from_slice(option);
    }
    message
}

/// The usual grant: the address for an hour, preferred half of it, T1 and T2 of 600 and 1200 seconds, and a DNS server.
fn grant(request: &[u8], kind: u8) -> Vec<u8> {
    answer(
        request,
        kind,
        SERVER,
        &[
            association(IAID, 600, 1_200, &address(LEASED, 1_800, 3_600, &[])),
            option(OPTION_DNS, &DNS.octets()),
        ],
    )
}

/// The options of a message the client sent.
fn sent_options(message: &[u8]) -> Vec<(u16, Vec<u8>)> {
    options(&message[4..])
        .unwrap()
        .into_iter()
        .map(|(code, data)| (code, data.to_vec()))
        .collect()
}

fn sent(message: &[u8], code: u16) -> Option<Vec<u8>> {
    sent_options(message)
        .into_iter()
        .find(|(found, _)| *found == code)
        .map(|(_, data)| data)
}

fn client_id(message: &[u8]) -> Vec<u8> {
    sent(message, OPTION_CLIENT).unwrap()
}

/// A client whose first message is due, and that message.
fn soliciting(addresses: bool) -> (Client, Vec<u8>, u64) {
    let mut client = Client::new(MAC, addresses, 7, 0);
    let at = client.next_deadline();
    assert!(
        at > 0 && at <= SECOND,
        "within a second of starting, as seeded"
    );
    assert_eq!(client.transmission(at - 1), None, "not before");
    let message = client.transmission(at).unwrap();
    (client, message, at)
}

/// A client bound to the usual grant at `at`, with its Request.
fn bound() -> (Client, u64) {
    let (mut client, solicit, at) = soliciting(true);
    assert_eq!(client.receive(&grant(&solicit, ADVERTISE), at), None);
    let request = client.transmission(at).unwrap();
    let event = client.receive(&grant(&request, REPLY), at);
    assert!(matches!(event, Some(Event::Configured(_))));
    (client, at)
}

#[test]
fn solicits_with_its_identity_and_what_it_wants() {
    let (_, message, _) = soliciting(true);
    assert_eq!(message[0], SOLICIT);
    assert_eq!(
        client_id(&message),
        [0, 3, 0, 1, 0x52, 0x54, 0x00, 0x12, 0x34, 0x56]
    );
    assert_eq!(sent(&message, OPTION_ELAPSED), Some(vec![0, 0]));
    assert_eq!(sent(&message, OPTION_REQUESTED), Some(vec![0, 23, 0, 82]));
    // An identity association without an address, T1 or T2.
    let association = sent(&message, OPTION_IA_NA).unwrap();
    assert_eq!(association, [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(sent(&message, OPTION_SERVER), None);
}

#[test]
fn retransmits_with_backoff_up_to_the_maximum() {
    let (mut client, _, mut at) = soliciting(true);
    let mut timeouts = Vec::new();
    for _ in 0..16 {
        let next = client.next_deadline();
        assert_eq!(client.transmission(next - 1), None, "not before it is due");
        assert!(client.transmission(next).is_some());
        timeouts.push(next - at);
        at = next;
    }
    // The first, only later than a second; then about double, within a tenth.
    assert!(
        timeouts[0] > SECOND && timeouts[0] <= SECOND + SECOND / 10,
        "{}",
        timeouts[0]
    );
    for pair in timeouts.windows(2).take(8) {
        let ratio = pair[1] as f64 / pair[0] as f64;
        assert!((1.7..=2.3).contains(&ratio), "{pair:?}");
    }
    // Then about the maximum, an hour.
    let last = *timeouts.last().unwrap();
    assert!((3_240 * SECOND..=3_960 * SECOND).contains(&last), "{last}");
    // The elapsed time, in hundredths of a second, at most 0xFFFF.
    let message = client.transmission(client.next_deadline()).unwrap();
    assert_eq!(sent(&message, OPTION_ELAPSED), Some(vec![0xFF, 0xFF]));
}

#[test]
fn leases_renews_rebinds_and_loses_an_address() {
    let (mut client, solicit, at) = soliciting(true);
    // The Advertise is taken, and the address it offers requested of its server.
    assert_eq!(client.receive(&grant(&solicit, ADVERTISE), at), None);
    let request = client.transmission(at).unwrap();
    assert_eq!(request[0], REQUEST);
    assert_ne!(request[1..4], solicit[1..4], "a new exchange");
    assert_eq!(sent(&request, OPTION_SERVER).as_deref(), Some(SERVER));
    let requested = sent(&request, OPTION_IA_NA).unwrap();
    assert_eq!(&requested[16..32], &LEASED.octets());
    let lease = Lease {
        address: Some(Leased {
            address: LEASED,
            preferred: 1_800,
            valid: 3_600,
        }),
        dns: vec![DNS],
    };
    assert_eq!(
        client.receive(&grant(&request, REPLY), at),
        Some(Event::Configured(lease.clone()))
    );
    assert_eq!(client.lease(), Some(&lease));
    // Nothing until T1, then a Renew to the server.
    assert_eq!(client.next_deadline(), at + 600 * SECOND);
    assert_eq!(client.poll(at + 599 * SECOND), None);
    assert_eq!(client.transmission(at + 599 * SECOND), None);
    let renewal = at + 600 * SECOND;
    assert_eq!(client.poll(renewal), None);
    let renew = client.transmission(renewal).unwrap();
    assert_eq!(renew[0], RENEW);
    assert_eq!(sent(&renew, OPTION_SERVER).as_deref(), Some(SERVER));
    assert_eq!(
        &sent(&renew, OPTION_IA_NA).unwrap()[16..32],
        &LEASED.octets()
    );
    // Unanswered until T2: a Rebind, to any server.
    let rebinding = at + 1_200 * SECOND;
    assert_eq!(client.next_deadline(), renewal + client.timeout);
    assert_eq!(client.poll(rebinding), None);
    let rebind = client.transmission(rebinding).unwrap();
    assert_eq!(rebind[0], REBIND);
    assert_eq!(sent(&rebind, OPTION_SERVER), None);
    assert_eq!(
        &sent(&rebind, OPTION_IA_NA).unwrap()[16..32],
        &LEASED.octets()
    );
    // Another server rebinds it.
    let event = client.receive(
        &answer(
            &rebind,
            REPLY,
            OTHER,
            &[association(IAID, 0, 0, &address(LEASED, 1_000, 2_000, &[]))],
        ),
        rebinding,
    );
    assert!(matches!(event, Some(Event::Configured(_))));
    // T1 and T2 of none: half and four fifths of the preferred lifetime.
    assert_eq!(client.next_deadline(), rebinding + 500 * SECOND);
    assert_eq!(client.poll(rebinding + 500 * SECOND), None);
    let renew = client.transmission(rebinding + 500 * SECOND).unwrap();
    assert_eq!(sent(&renew, OPTION_SERVER).as_deref(), Some(OTHER));
    assert_eq!(client.poll(rebinding + 800 * SECOND), None);
    client.transmission(rebinding + 800 * SECOND).unwrap();
    // Unanswered until it expires: lost, and solicited again.
    assert_eq!(
        client.next_deadline(),
        rebinding + 800 * SECOND + client.timeout
    );
    assert_eq!(client.poll(rebinding + 2_000 * SECOND), Some(Event::Lost));
    assert_eq!(client.lease(), None);
    assert_eq!(
        client.transmission(rebinding + 2_000 * SECOND).unwrap()[0],
        SOLICIT
    );
}

#[test]
fn keeps_the_address_through_failed_renewals() {
    let (mut client, at) = bound();
    let renewal = at + 600 * SECOND;
    client.poll(renewal);
    let renew = client.transmission(renewal).unwrap();
    let ours = |valid: u32| association(IAID, 0, 0, &address(LEASED, valid / 2, valid, &[]));
    let status = |code: u16| option(OPTION_STATUS, &code.to_be_bytes());
    // From another server than the one renewed with, a failure, or a success that leaves the address out: kept, and renewed again.
    for (reply, why) in [
        (
            answer(&renew, REPLY, OTHER, &[ours(3_600)]),
            "another server",
        ),
        (
            answer(&renew, REPLY, SERVER, &[status(1), ours(3_600)]),
            "UnspecFail",
        ),
        (
            answer(&renew, REPLY, SERVER, &[association(IAID, 0, 0, &[])]),
            "left out",
        ),
        (
            answer(
                &renew,
                REPLY,
                SERVER,
                &[association(IAID, 0, 0, &address(OTHER_ADDRESS, 1, 2, &[]))],
            ),
            "another address",
        ),
        (
            answer(
                &renew,
                REPLY,
                SERVER,
                &[association(
                    IAID,
                    0,
                    0,
                    &[status(2), address(LEASED, 1, 2, &[])].concat(),
                )],
            ),
            "the association failed otherwise",
        ),
        (answer(&renew, REPLY, SERVER, &[]), "no association"),
    ] {
        assert_eq!(client.receive(&reply, renewal), None, "{why}");
        assert!(client.lease().is_some(), "{why}");
    }
    let again = client.next_deadline();
    let renew = client.transmission(again).unwrap();
    assert_eq!(renew[0], RENEW);
    // No binding for it: asked for again of the server, still held.
    let refusal = answer(
        &renew,
        REPLY,
        SERVER,
        &[association(IAID, 0, 0, &status(3))],
    );
    assert_eq!(client.receive(&refusal, again), None);
    assert!(client.lease().is_some());
    let request = client.transmission(again).unwrap();
    assert_eq!(request[0], REQUEST);
    assert_eq!(sent(&request, OPTION_SERVER).as_deref(), Some(SERVER));
    assert_eq!(
        &sent(&request, OPTION_IA_NA).unwrap()[16..32],
        &LEASED.octets()
    );
    // A failure to that Request: retried, still held.
    assert_eq!(
        client.receive(&answer(&request, REPLY, SERVER, &[status(1)]), again),
        None
    );
    assert!(client.lease().is_some());
    // Granted again; then, at the next renewal, said to be no longer valid: lost.
    assert!(matches!(
        client.receive(&grant(&request, REPLY), again),
        Some(Event::Configured(_))
    ));
    let renewal = again + 600 * SECOND;
    client.poll(renewal);
    let renew = client.transmission(renewal).unwrap();
    assert_eq!(
        client.receive(&answer(&renew, REPLY, SERVER, &[ours(0)]), renewal),
        Some(Event::Lost)
    );
    assert_eq!(client.lease(), None);
    assert_eq!(client.transmission(renewal).unwrap()[0], SOLICIT);
}

/// A bound client rebinding, told by another server that it has no binding, and its Request to that server.
fn asking_again() -> (Client, Vec<u8>, u64, u64) {
    let (mut client, at) = bound();
    let rebinding = at + 1_200 * SECOND;
    client.poll(at + 600 * SECOND);
    client.poll(rebinding);
    let rebind = client.transmission(rebinding).unwrap();
    assert_eq!(rebind[0], REBIND);
    let refusal = answer(
        &rebind,
        REPLY,
        OTHER,
        &[association(
            IAID,
            0,
            0,
            &option(OPTION_STATUS, &3u16.to_be_bytes()),
        )],
    );
    assert_eq!(client.receive(&refusal, rebinding), None);
    let request = client.transmission(rebinding).unwrap();
    assert_eq!(request[0], REQUEST);
    assert_eq!(sent(&request, OPTION_SERVER).as_deref(), Some(OTHER));
    (client, request, at, rebinding)
}

#[test]
fn asks_again_for_an_address_held_until_it_expires() {
    // Unanswered ten times: Rebinds again, to any server, the address still held.
    let (mut client, _, _, _) = asking_again();
    for _ in 1..REQUEST_ATTEMPTS {
        let now = client.next_deadline();
        assert_eq!(client.transmission(now).unwrap()[0], REQUEST);
    }
    let now = client.next_deadline();
    assert_eq!(client.transmission(now).unwrap()[0], REBIND);
    assert!(client.lease().is_some());
    // Refused an address by the server asked: lost.
    let (mut client, request, _, now) = asking_again();
    let none = answer(
        &request,
        REPLY,
        OTHER,
        &[association(
            IAID,
            0,
            0,
            &option(OPTION_STATUS, &2u16.to_be_bytes()),
        )],
    );
    assert_eq!(client.receive(&none, now), Some(Event::Lost));
    // Unanswered: lost when the lease ends.
    let (mut client, _, at, _) = asking_again();
    assert!(client.next_deadline() <= at + 3_600 * SECOND);
    assert_eq!(client.poll(at + 3_600 * SECOND), Some(Event::Lost));
}

#[test]
fn requests_ten_times_then_solicits_again() {
    let (mut client, solicit, mut at) = soliciting(true);
    client.receive(&grant(&solicit, ADVERTISE), at);
    for _ in 0..REQUEST_ATTEMPTS {
        assert_eq!(client.transmission(at).unwrap()[0], REQUEST);
        at = client.next_deadline();
    }
    assert_eq!(client.transmission(at).unwrap()[0], SOLICIT);
    // Refused, as by a server with no address left: solicited again at once.
    let (mut client, solicit, at) = soliciting(true);
    client.receive(&grant(&solicit, ADVERTISE), at);
    let request = client.transmission(at).unwrap();
    // A failure: retried.
    let failure = answer(
        &request,
        REPLY,
        SERVER,
        &[option(OPTION_STATUS, &1u16.to_be_bytes())],
    );
    assert_eq!(client.receive(&failure, at), None);
    assert_eq!(
        client.transmission(client.next_deadline()).unwrap()[0],
        REQUEST
    );
    let none = answer(
        &request,
        REPLY,
        SERVER,
        &[association(
            IAID,
            0,
            0,
            &option(OPTION_STATUS, &2u16.to_be_bytes()),
        )],
    );
    assert_eq!(client.receive(&none, at), None);
    assert_eq!(client.transmission(at).unwrap()[0], SOLICIT);
}

#[test]
fn ignores_what_is_not_for_it() {
    let (mut client, solicit, at) = soliciting(true);
    let mut wrong = grant(&solicit, ADVERTISE);
    wrong[3] ^= 1;
    let mut stranger = grant(&solicit, ADVERTISE);
    stranger[9] ^= 1;
    let anonymous = {
        let mut message = vec![ADVERTISE];
        message.extend_from_slice(&solicit[1..4]);
        message.extend(option(OPTION_CLIENT, &client_id(&solicit)));
        message.extend(association(IAID, 0, 0, &address(LEASED, 1, 2, &[])));
        message
    };
    let without = answer(
        &solicit,
        ADVERTISE,
        SERVER,
        &[option(OPTION_STATUS, &2u16.to_be_bytes())],
    );
    let other_iaid = answer(
        &solicit,
        ADVERTISE,
        SERVER,
        &[association(7, 0, 0, &address(LEASED, 1, 2, &[]))],
    );
    let mut truncated = grant(&solicit, ADVERTISE);
    truncated.truncate(truncated.len() - 3);
    let reply = grant(&solicit, REPLY);
    for (message, why) in [
        (wrong, "another transaction"),
        (stranger, "another client"),
        (anonymous, "no server"),
        (without, "no address"),
        (other_iaid, "another association"),
        (truncated, "cut short"),
        (reply, "a Reply while soliciting"),
        (vec![ADVERTISE, 0], "too short"),
        (vec![], "empty"),
    ] {
        assert_eq!(client.receive(&message, at), None, "{why}");
        assert_eq!(client.transmission(at), None, "{why}: still soliciting");
    }
    // A Reply to the request from another server than the one requested of.
    client.receive(&grant(&solicit, ADVERTISE), at);
    let request = client.transmission(at).unwrap();
    let elsewhere = answer(
        &request,
        REPLY,
        OTHER,
        &[association(IAID, 0, 0, &address(LEASED, 1, 2, &[]))],
    );
    assert_eq!(client.receive(&elsewhere, at), None);
    assert!(client.lease().is_none());
}

#[test]
fn reads_only_sensible_addresses() {
    let (_, solicit, _) = soliciting(true);
    let parse = |inner: &[u8]| {
        Message::parse(&answer(
            &solicit,
            REPLY,
            SERVER,
            &[association(IAID, 0, 0, inner)],
        ))
        .unwrap()
        .leased(&[])
    };
    // Preferred longer than valid, withheld by its own status, or no longer valid: none.
    assert_eq!(parse(&address(LEASED, 10, 5, &[])), None);
    assert_eq!(
        parse(&address(
            LEASED,
            1,
            2,
            &option(OPTION_STATUS, &2u16.to_be_bytes())
        )),
        None
    );
    assert_eq!(parse(&address(LEASED, 0, 0, &[])), None);
    // A good one after them, with an empty status, which is success.
    let both = [
        address(LEASED, 0, 0, &[]),
        address(LEASED, 1, 2, &option(OPTION_STATUS, &[])),
    ]
    .concat();
    assert_eq!(parse(&both).map(|leased| leased.valid), Some(2));
    // Malformed: an address cut short, an association without its times, an option inside running past it.
    for inner in [
        option(OPTION_ADDRESS, &[0; 20]),
        option(OPTION_ADDRESS, &[[0u8; 24].as_slice(), &[0, 1]].concat()),
    ] {
        assert!(
            Message::parse(&answer(
                &solicit,
                REPLY,
                SERVER,
                &[association(IAID, 0, 0, &inner)]
            ))
            .is_none()
        );
    }
    assert!(
        Message::parse(&answer(
            &solicit,
            REPLY,
            SERVER,
            &[option(OPTION_IA_NA, &[0, 0, 0, 1, 0])]
        ))
        .is_none()
    );
    // An option inside the association running past it; and one the client does not know, passed over.
    let past = [[0, 0, 0, 1].as_slice(), &[0; 8], &[0, 99, 0, 30]].concat();
    assert!(
        Message::parse(&answer(
            &solicit,
            REPLY,
            SERVER,
            &[option(OPTION_IA_NA, &past)]
        ))
        .is_none()
    );
    let unknown = [option(99, &[1, 2]), address(LEASED, 1, 2, &[])].concat();
    assert_eq!(parse(&unknown).map(|leased| leased.address), Some(LEASED));
    // DNS servers: multicast and unspecified ones left out, and at most four.
    let servers: Vec<u8> = [Ipv6Addr::UNSPECIFIED, SERVERS, DNS, DNS, DNS, DNS, DNS]
        .iter()
        .flat_map(|server| server.octets())
        .collect();
    let message = Message::parse(&answer(
        &solicit,
        REPLY,
        SERVER,
        &[option(OPTION_DNS, &servers)],
    ))
    .unwrap();
    assert_eq!(message.dns, vec![DNS; 4]);
}

#[test]
fn asks_for_other_configuration_alone() {
    let (mut client, request, at) = soliciting(false);
    assert_eq!(request[0], INFORMATION_REQUEST);
    assert_eq!(sent(&request, OPTION_IA_NA), None);
    assert_eq!(
        sent(&request, OPTION_REQUESTED),
        Some(vec![0, 23, 0, 32, 0, 83])
    );
    // Refused: still asking.
    let refused = answer(
        &request,
        REPLY,
        SERVER,
        &[option(OPTION_STATUS, &1u16.to_be_bytes())],
    );
    assert_eq!(client.receive(&refused, at), None);
    // A refresh time shorter than the least is held to it.
    let reply = answer(
        &request,
        REPLY,
        SERVER,
        &[
            option(OPTION_DNS, &DNS.octets()),
            option(OPTION_REFRESH, &60u32.to_be_bytes()),
        ],
    );
    let lease = Lease {
        address: None,
        dns: vec![DNS],
    };
    assert_eq!(client.receive(&reply, at), Some(Event::Configured(lease)));
    assert_eq!(client.next_deadline(), at + 600 * SECOND);
    assert_eq!(client.conflict(at), None, "no address to give up");
    assert_eq!(client.poll(at + 600 * SECOND), None);
    let again = client.transmission(at + 600 * SECOND).unwrap();
    assert_eq!(again[0], INFORMATION_REQUEST);
    // Without one: a day.
    let reply = answer(&again, REPLY, SERVER, &[]);
    client.receive(&reply, at + 600 * SECOND);
    assert_eq!(client.next_deadline(), at + 600 * SECOND + 86_400 * SECOND);
}

#[test]
fn declines_an_address_found_to_be_anothers() {
    let (mut client, at) = bound();
    assert_eq!(client.conflict(at), Some(Event::Lost));
    assert_eq!(client.lease(), None);
    assert_eq!(client.conflict(at), None, "nothing leased");
    // Declined to its server, with the address, asking for nothing.
    let decline = client.transmission(at).unwrap();
    assert_eq!(decline[0], DECLINE);
    assert_eq!(sent(&decline, OPTION_SERVER).as_deref(), Some(SERVER));
    assert_eq!(
        &sent(&decline, OPTION_IA_NA).unwrap()[16..32],
        &LEASED.octets()
    );
    assert_eq!(sent(&decline, OPTION_REQUESTED), None);
    // Answered by another server: still declining; by its own, whatever it says: soliciting.
    assert_eq!(
        client.receive(&answer(&decline, REPLY, OTHER, &[]), at),
        None
    );
    let again = client.next_deadline();
    assert_eq!(client.transmission(again).unwrap()[0], DECLINE);
    let reply = answer(
        &decline,
        REPLY,
        SERVER,
        &[option(OPTION_STATUS, &1u16.to_be_bytes())],
    );
    assert_eq!(client.receive(&reply, again), None);
    let solicit = client.transmission(again).unwrap();
    assert_eq!(solicit[0], SOLICIT);
    // The declined address, offered again, is not taken; another is.
    assert_eq!(client.receive(&grant(&solicit, ADVERTISE), again), None);
    assert_eq!(client.transmission(again), None, "still soliciting");
    let other = answer(
        &solicit,
        ADVERTISE,
        SERVER,
        &[association(
            IAID,
            0,
            0,
            &address(OTHER_ADDRESS, 1_800, 3_600, &[]),
        )],
    );
    client.receive(&other, again);
    let request = client.transmission(again).unwrap();
    assert_eq!(
        &sent(&request, OPTION_IA_NA).unwrap()[16..32],
        &OTHER_ADDRESS.octets()
    );
    // A Decline unanswered five times: soliciting.
    let (mut client, at) = bound();
    client.conflict(at);
    let mut now = at;
    for _ in 0..DECLINE_ATTEMPTS {
        assert_eq!(client.transmission(now).unwrap()[0], DECLINE);
        now = client.next_deadline();
    }
    assert_eq!(client.transmission(now).unwrap()[0], SOLICIT);
}

#[test]
fn remembers_the_last_addresses_declined() {
    let (mut client, mut solicit, mut at) = soliciting(true);
    let addresses: Vec<Ipv6Addr> = (1..=DECLINED_LIMIT as u16 + 1)
        .map(|index| Ipv6Addr::new(0x2001, 0xDB8, 7, 0, 0, 0, 0, index))
        .collect();
    let offer = |solicit: &[u8], leased: Ipv6Addr| {
        answer(
            solicit,
            ADVERTISE,
            SERVER,
            &[association(IAID, 0, 0, &address(leased, 1_800, 3_600, &[]))],
        )
    };
    for &leased in &addresses {
        client.receive(&offer(&solicit, leased), at);
        let request = client.transmission(at).unwrap();
        let reply = answer(
            &request,
            REPLY,
            SERVER,
            &[association(IAID, 0, 0, &address(leased, 1_800, 3_600, &[]))],
        );
        assert!(client.receive(&reply, at).is_some());
        client.conflict(at);
        let decline = client.transmission(at).unwrap();
        client.receive(&answer(&decline, REPLY, SERVER, &[]), at);
        solicit = client.transmission(at).unwrap();
        at += SECOND;
    }
    // The first is forgotten, and may be taken again; the last is not.
    client.receive(&offer(&solicit, *addresses.last().unwrap()), at);
    assert_eq!(client.transmission(at), None);
    client.receive(&offer(&solicit, addresses[0]), at);
    assert_eq!(client.transmission(at).unwrap()[0], REQUEST);
}

#[test]
fn takes_servers_greatest_timeouts() {
    let (mut client, solicit, at) = soliciting(true);
    // An Advertise without an address still sets SOL_MAX_RT; one outside its range is ignored.
    let offer = |seconds: u32| {
        answer(
            &solicit,
            ADVERTISE,
            SERVER,
            &[
                option(OPTION_STATUS, &2u16.to_be_bytes()),
                option(OPTION_SOLICIT_MAXIMUM, &seconds.to_be_bytes()),
            ],
        )
    };
    for seconds in [10, 120, 100_000] {
        assert_eq!(client.receive(&offer(seconds), at), None);
    }
    let mut previous = at;
    let mut last = 0;
    for _ in 0..12 {
        let next = client.next_deadline();
        client.transmission(next).unwrap();
        last = next - previous;
        previous = next;
    }
    assert!((108 * SECOND..=132 * SECOND).contains(&last), "{last}");
    // INF_MAX_RT likewise, for Information-Requests.
    let (mut client, request, at) = soliciting(false);
    let failure = answer(
        &request,
        REPLY,
        SERVER,
        &[
            option(OPTION_STATUS, &1u16.to_be_bytes()),
            option(OPTION_INFORMATION_MAXIMUM, &60u32.to_be_bytes()),
        ],
    );
    assert_eq!(client.receive(&failure, at), None);
    let mut previous = at;
    for _ in 0..12 {
        let next = client.next_deadline();
        client.transmission(next).unwrap();
        last = next - previous;
        previous = next;
    }
    assert!((54 * SECOND..=66 * SECOND).contains(&last), "{last}");
}

#[test]
fn keeps_an_infinite_lease() {
    let (mut client, solicit, at) = soliciting(true);
    client.receive(&grant(&solicit, ADVERTISE), at);
    let request = client.transmission(at).unwrap();
    let forever = answer(
        &request,
        REPLY,
        SERVER,
        &[association(
            IAID,
            0,
            0,
            &address(LEASED, INFINITE, INFINITE, &[]),
        )],
    );
    assert!(client.receive(&forever, at).is_some());
    assert_eq!(client.next_deadline(), u64::MAX);
    assert_eq!(client.poll(u64::MAX - 1), None);
    // An association whose T1 is after its T2 is discarded, so the Reply leases nothing: soliciting again.
    let (mut client, solicit, at) = soliciting(true);
    client.receive(&grant(&solicit, ADVERTISE), at);
    let request = client.transmission(at).unwrap();
    let odd = answer(
        &request,
        REPLY,
        SERVER,
        &[association(
            IAID,
            900,
            300,
            &address(LEASED, 1_000, 2_000, &[]),
        )],
    );
    assert_eq!(client.receive(&odd, at), None);
    assert_eq!(client.transmission(at).unwrap()[0], SOLICIT);
    // T1 of the server's own, but no T2: T1 kept within the default T2.
    let (mut client, solicit, at) = soliciting(true);
    client.receive(&grant(&solicit, ADVERTISE), at);
    let request = client.transmission(at).unwrap();
    let late = answer(
        &request,
        REPLY,
        SERVER,
        &[association(
            IAID,
            900,
            0,
            &address(LEASED, 1_000, 2_000, &[]),
        )],
    );
    client.receive(&late, at);
    assert_eq!(client.next_deadline(), at + 800 * SECOND);
}

#[test]
fn chooses_renewal_times_that_make_sense() {
    let bind = |renewal, rebinding, preferred, valid| {
        let (mut client, solicit, at) = soliciting(true);
        client.receive(&grant(&solicit, ADVERTISE), at);
        let request = client.transmission(at).unwrap();
        let reply = answer(
            &request,
            REPLY,
            SERVER,
            &[association(
                IAID,
                renewal,
                rebinding,
                &address(LEASED, preferred, valid, &[]),
            )],
        );
        assert!(client.receive(&reply, at).is_some());
        (client, at)
    };
    // Not preferred: from the valid lifetime.
    let (client, at) = bind(0, 0, 0, 100);
    assert_eq!(client.next_deadline(), at + 50 * SECOND);
    // So short that half is nothing: a second.
    let (client, at) = bind(0, 0, 0, 1);
    assert_eq!(client.next_deadline(), at + SECOND);
    // T1 after the lease ends: given up when it ends.
    let (mut client, at) = bind(5_000, 6_000, 100, 200);
    assert_eq!(client.next_deadline(), at + 200 * SECOND);
    assert_eq!(client.poll(at + 199 * SECOND), None);
    assert_eq!(client.poll(at + 200 * SECOND), Some(Event::Lost));
}

#[test]
fn takes_only_addresses_a_server_may_lease() {
    let (_, solicit, _) = soliciting(true);
    let offered = |leased: Ipv6Addr| {
        Message::parse(&answer(
            &solicit,
            ADVERTISE,
            SERVER,
            &[association(IAID, 0, 0, &address(leased, 1, 2, &[]))],
        ))
        .unwrap()
        .leased(&[])
    };
    for refused in [
        Ipv6Addr::UNSPECIFIED,
        Ipv6Addr::LOCALHOST,
        SERVERS,
        Ipv6Addr::new(0xFE80, 0, 0, 0, 0x5054, 0xFF, 0xFE12, 0x3456),
        Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped(),
    ] {
        assert_eq!(offered(refused), None, "{refused}");
    }
    let unique_local = Ipv6Addr::new(0xFD20, 0xCE, 0, 0, 0, 0, 0, 2);
    assert_eq!(
        offered(unique_local).map(|leased| leased.address),
        Some(unique_local)
    );
    // DNS servers likewise: link-local and loopback ones, which need a scope or are this host, left out.
    let servers: Vec<u8> = [
        Ipv6Addr::LOCALHOST,
        Ipv6Addr::new(0xFE80, 0, 0, 0, 0, 0, 0, 1),
        DNS,
    ]
    .iter()
    .flat_map(|server| server.octets())
    .collect();
    let message = Message::parse(&answer(
        &solicit,
        REPLY,
        SERVER,
        &[option(OPTION_DNS, &servers)],
    ))
    .unwrap();
    assert_eq!(message.dns, vec![DNS]);
}

#[test]
fn reads_the_first_association_that_makes_sense() {
    let (_, solicit, _) = soliciting(true);
    let good = association(IAID, 0, 0, &address(LEASED, 1, 2, &[]));
    let odd = association(IAID, 900, 300, &address(OTHER_ADDRESS, 1, 2, &[]));
    for (associations, expected) in [
        ([good.clone(), odd.clone()], LEASED),
        (
            [
                odd.clone(),
                association(IAID, 0, 0, &address(OTHER_ADDRESS, 1, 2, &[])),
            ],
            OTHER_ADDRESS,
        ),
    ] {
        let message = Message::parse(&answer(&solicit, ADVERTISE, SERVER, &associations)).unwrap();
        assert_eq!(
            message.leased(&[]).map(|leased| leased.address),
            Some(expected)
        );
    }
}

#[test]
fn declines_to_the_server_asked_again() {
    // Rebinding, another server has no binding, and while it is asked again the address is found to be another's: declined to that server.
    let (mut client, _, _, now) = asking_again();
    assert_eq!(client.conflict(now), Some(Event::Lost));
    let decline = client.transmission(now).unwrap();
    assert_eq!(decline[0], DECLINE);
    assert_eq!(sent(&decline, OPTION_SERVER).as_deref(), Some(OTHER));
}

/// Run `client`'s timers at `t` and send all it has to: then it has nothing more to do at `t`.
fn settle(client: &mut Client, t: u64) -> Vec<Vec<u8>> {
    client.poll(t);
    let mut sent = Vec::new();
    while let Some(message) = client.transmission(t) {
        sent.push(message);
        assert!(sent.len() < 4, "sends without end at {t}");
    }
    assert!(client.next_deadline() > t, "due again at once at {t}");
    sent
}

#[test]
fn never_falls_due_again_at_once() {
    // Through every state: soliciting, requesting, bound, renewing, rebinding, asking again, declining.
    let (mut client, solicit, at) = soliciting(true);
    settle(&mut client, at);
    client.receive(&grant(&solicit, ADVERTISE), at);
    let request = settle(&mut client, at).remove(0);
    client.receive(&grant(&request, REPLY), at);
    settle(&mut client, at);
    let renewal = client.next_deadline();
    let renew = settle(&mut client, renewal).remove(0);
    assert_eq!(renew[0], RENEW);
    let rebinding = renewal + 600 * SECOND;
    let rebind = settle(&mut client, rebinding).remove(0);
    assert_eq!(rebind[0], REBIND);
    let refusal = answer(
        &rebind,
        REPLY,
        OTHER,
        &[association(
            IAID,
            0,
            0,
            &option(OPTION_STATUS, &3u16.to_be_bytes()),
        )],
    );
    client.receive(&refusal, rebinding);
    assert_eq!(settle(&mut client, rebinding)[0][0], REQUEST);
    client.conflict(rebinding);
    assert_eq!(settle(&mut client, rebinding)[0][0], DECLINE);
    // Each later deadline, a while.
    for _ in 0..20 {
        let t = client.next_deadline();
        settle(&mut client, t);
    }
    // And for other configuration alone.
    let (mut client, request, at) = soliciting(false);
    settle(&mut client, at);
    client.receive(&answer(&request, REPLY, SERVER, &[]), at);
    settle(&mut client, at);
    let refresh = client.next_deadline();
    assert_eq!(settle(&mut client, refresh)[0][0], INFORMATION_REQUEST);
}
