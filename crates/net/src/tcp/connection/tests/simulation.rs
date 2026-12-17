// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A simulated path between two connections, for measuring how they behave on networks that delay, queue and lose segments: each direction is a link with a propagation delay, a bottleneck rate at which segments leave it one after another, a drop-tail queue in front of that bottleneck, and losses, chosen or random. Time is simulated, so a transfer of seconds runs in milliseconds, and the same path gives the same result every time.

use super::*;
use alloc::collections::VecDeque;

const MILLISECOND: u64 = 1_000_000;
const SECOND: u64 = 1_000_000_000;
/// The IPv4 and Ethernet headers that a segment's size on the wire adds to its TCP header and payload.
const FRAMING: usize = 20 + 14;

/// One direction of a path.
#[derive(Clone)]
pub(super) struct Link {
    /// One-way propagation delay, in nanoseconds.
    pub delay: u64,
    /// The bottleneck's rate, in bytes per second.
    pub rate: u64,
    /// The bytes that may wait for the bottleneck; a segment that would exceed them is dropped.
    pub queue: usize,
    /// The data segments to drop, by their index among those this link carries, retransmissions included.
    pub drops: Vec<u64>,
    /// Random loss of any segment, in parts per million, from a seeded generator.
    pub loss: u32,
    pub seed: u64,
}

impl Link {
    /// A link of `rate` bytes per second, `delay` nanoseconds one way, and a queue of a bandwidth-delay product of the round trip, as many paths have.
    pub fn new(rate: u64, delay: u64) -> Self {
        Self {
            delay,
            rate,
            queue: (rate as u128 * 2 * delay as u128 / SECOND as u128) as usize,
            drops: Vec::new(),
            loss: 0,
            seed: 1,
        }
    }

    pub fn dropping(self, drops: &[u64]) -> Self {
        Self {
            drops: drops.to_vec(),
            ..self
        }
    }

    pub fn losing(self, loss: u32, seed: u64) -> Self {
        Self { loss, seed, ..self }
    }
}

/// A link's state: what is queued for the bottleneck, and in flight after it.
struct Direction {
    link: Link,
    /// When the bottleneck finishes sending each queued segment, and its size.
    queued: VecDeque<(u64, usize)>,
    /// Segments past the bottleneck, by arrival.
    in_flight: VecDeque<(u64, Segment)>,
    data_sent: u64,
    random: u64,
    dropped: u64,
}

impl Direction {
    fn new(link: Link) -> Self {
        let random = link.seed | 1;
        Self {
            link,
            queued: VecDeque::new(),
            in_flight: VecDeque::new(),
            data_sent: 0,
            random,
            dropped: 0,
        }
    }

    fn chance(&mut self) -> u32 {
        let mut x = self.random;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.random = x;
        (x % 1_000_000) as u32
    }

    /// Put a segment sent at `now` on the link, unless it is lost or the queue is full.
    fn send(&mut self, now: u64, header: &Header, payload: Vec<u8>) {
        while self.queued.front().is_some_and(|&(end, _)| end <= now) {
            self.queued.pop_front();
        }
        let size = FRAMING + header.length() + payload.len();
        let chosen = !payload.is_empty() && {
            self.data_sent += 1;
            self.link.drops.contains(&(self.data_sent - 1))
        };
        let random = self.link.loss > 0 && self.chance() < self.link.loss;
        let waiting: usize = self.queued.iter().map(|&(_, size)| size).sum();
        if chosen || random || waiting + size > self.link.queue {
            self.dropped += 1;
            return;
        }
        let start = self.queued.back().map_or(now, |&(end, _)| end.max(now));
        let end = start + (size as u64 * SECOND).div_ceil(self.link.rate);
        self.queued.push_back((end, size));
        let arrival = end + self.link.delay;
        let at = self.in_flight.partition_point(|&(time, _)| time <= arrival);
        self.in_flight.insert(at, (arrival, (*header, payload)));
    }

    fn next_arrival(&self) -> Option<u64> {
        self.in_flight.front().map(|&(time, _)| time)
    }

    /// The segments arrived by `now`.
    fn arrived(&mut self, now: u64) -> Vec<Segment> {
        let mut arrived = Vec::new();
        while self.in_flight.front().is_some_and(|&(time, _)| time <= now) {
            arrived.push(self.in_flight.pop_front().unwrap().1);
        }
        arrived
    }
}

/// How a transfer went.
#[derive(Debug)]
pub(super) struct Transfer {
    /// From the first byte written to the last read, in nanoseconds.
    pub elapsed: u64,
    pub sender: Statistics,
    /// Segments the path dropped, forward and back.
    pub dropped: (u64, u64),
    /// The sender's send buffer and the receiver's receive buffer, as autotuning left them.
    pub buffers: (usize, usize),
}

impl Transfer {
    /// Bytes per second.
    pub fn goodput(&self, bytes: usize) -> u64 {
        (bytes as u128 * SECOND as u128 / self.elapsed as u128) as u64
    }
}

/// Send `bytes` from one connection to another, through `forward`, with acknowledgments back through `reverse`, and return how it went once the receiver has read every byte, intact. Fails if that takes longer than `limit`. The connections use timestamps and selective acknowledgments, as Linux does by default.
pub(super) fn transfer(bytes: usize, forward: Link, reverse: Link, limit: u64) -> Transfer {
    transfer_with(true, Algorithm::Cubic, bytes, forward, reverse, limit)
}

/// `transfer`, with selective acknowledgments only if `sack`, and otherwise NewReno's recovery, and `algorithm`'s congestion control.
pub(super) fn transfer_with(
    sack: bool,
    algorithm: Algorithm,
    bytes: usize,
    forward: Link,
    reverse: Link,
    limit: u64,
) -> Transfer {
    let (mut sender, mut receiver) = pair_with(true, sack);
    sender.algorithm = algorithm;
    // The pair shook hands at once, without the path's delay: the least round trip is the path's, measured from here.
    sender.least_round_trip = None;
    sender.set_nodelay(true);
    let data: Vec<u8> = (0..bytes).map(|index| (index % 251) as u8).collect();
    let (mut forward, mut reverse) = (Direction::new(forward), Direction::new(reverse));
    let (mut written, mut received) = (0, Vec::with_capacity(bytes));
    let mut now = 0;
    let mut last = 0;
    loop {
        while written < bytes {
            match sender.write([&data[written..]]) {
                Ok(length) => written += length,
                Err(Error::WouldBlock) => break,
                Err(error) => panic!("{error}"),
            }
        }
        sender.transmit(now, &mut |header, payload| {
            forward.send(now, header, payload.concat());
            true
        });
        receiver.transmit(now, &mut |header, payload| {
            reverse.send(now, header, payload.concat());
            true
        });
        if received.len() == bytes {
            assert!(received == data, "the data arrived intact");
            return Transfer {
                elapsed: now,
                sender: sender.statistics(),
                dropped: (forward.dropped, reverse.dropped),
                buffers: (sender.send_capacity, receiver.receive_capacity),
            };
        }
        now = [
            forward.next_arrival(),
            reverse.next_arrival(),
            sender.next_deadline(),
            receiver.next_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
        .expect("something to wait for");
        assert!(now >= last, "time goes forward");
        last = now;
        assert!(
            now < limit,
            "{} of {bytes} bytes after {} ms",
            received.len(),
            limit / MILLISECOND
        );
        for (header, payload) in forward.arrived(now) {
            receiver.receive(&header, &payload, now);
            // All the growth it asks for, which a socket table grants from its budget.
            receiver.grant(receiver.growth());
        }
        received.extend(read_all(&mut receiver));
        for (header, payload) in reverse.arrived(now) {
            sender.receive(&header, &payload, now);
            sender.grant(sender.growth());
        }
        sender.poll(now);
        receiver.poll(now);
    }
}

/// 100 Mbit/s, the path's rate in both directions, in bytes per second.
const RATE: u64 = 12_500_000;
/// 10 ms round trips.
const DELAY: u64 = 5 * MILLISECOND;
const MEGABYTE: usize = 1 << 20;

/// A path whose queue holds more than the connections' windows, so that it loses only what a test chooses.
fn deep() -> Link {
    Link {
        queue: 4 * MEGABYTE,
        ..Link::new(RATE, DELAY)
    }
}

/// A path whose queue holds one round trip's bytes (125 kB), which slow start overflows.
fn shallow() -> Link {
    Link::new(RATE, DELAY)
}

#[test]
fn fills_a_clean_path() {
    let transfer = transfer(4 * MEGABYTE, deep(), deep(), 2 * SECOND);
    assert_eq!(transfer.sender.retransmitted_segments, 0, "{transfer:?}");
    assert_eq!(transfer.dropped, (0, 0));
    // Within a tenth of the link's rate, which slow start's first round trips cost.
    assert!(
        transfer.goodput(4 * MEGABYTE) > RATE * 8 / 10,
        "{transfer:?}"
    );
}

#[test]
fn recovers_from_one_loss_without_a_timeout() {
    let transfer = transfer(MEGABYTE, deep().dropping(&[100]), deep(), 2 * SECOND);
    assert_eq!(transfer.sender.timeouts, 0, "{transfer:?}");
    assert_eq!(transfer.sender.fast_recoveries, 1, "{transfer:?}");
    assert_eq!(transfer.sender.retransmitted_segments, 1, "{transfer:?}");
}

#[test]
fn recovers_from_losses_in_one_window() {
    let transfer = transfer(
        MEGABYTE,
        deep().dropping(&[100, 102, 104, 106]),
        deep(),
        4 * SECOND,
    );
    assert_eq!(transfer.dropped.0, 4);
    assert_eq!(transfer.sender.timeouts, 0, "{transfer:?}");
    assert_eq!(transfer.sender.fast_recoveries, 1, "{transfer:?}");
    assert_eq!(transfer.sender.retransmitted_segments, 4, "{transfer:?}");
    // With SACK, the four holes are repaired in one round trip, as one is; NewReno repairs one a round trip, each found by a partial acknowledgment.
    let one = super::simulation::transfer(MEGABYTE, deep().dropping(&[100]), deep(), 2 * SECOND);
    assert!(
        transfer.elapsed < one.elapsed + 2 * MILLISECOND,
        "{transfer:?}, {one:?}"
    );
    let newreno = transfer_with(
        false,
        Algorithm::Reno,
        MEGABYTE,
        deep().dropping(&[100, 102, 104, 106]),
        deep(),
        4 * SECOND,
    );
    assert_eq!(newreno.sender.retransmitted_segments, 4, "{newreno:?}");
    assert!(
        newreno.elapsed > one.elapsed + 2 * 2 * DELAY,
        "{newreno:?}, {one:?}"
    );
}

#[test]
fn overflows_a_shallow_queue_in_slow_start() {
    // HyStart ends slow start near the bandwidth-delay product, but its bursts still overflow the queue a little, which SACK repairs in one recovery, keeping the link busy.
    let transfer = transfer(4 * MEGABYTE, shallow(), shallow(), 30 * SECOND);
    assert!(transfer.dropped.0 > 10, "{transfer:?}");
    assert_eq!(transfer.sender.timeouts, 0, "{transfer:?}");
    assert_eq!(transfer.sender.fast_recoveries, 1, "{transfer:?}");
    assert_eq!(
        transfer.sender.retransmitted_segments, transfer.dropped.0,
        "{transfer:?}"
    );
    assert!(
        transfer.goodput(4 * MEGABYTE) > RATE * 3 / 4,
        "{transfer:?}"
    );
    // NewReno repairs them at one a round trip, at about half the link's rate.
    let newreno = transfer_with(
        false,
        Algorithm::Reno,
        4 * MEGABYTE,
        shallow(),
        shallow(),
        30 * SECOND,
    );
    assert_eq!(newreno.sender.timeouts, 0, "{newreno:?}");
    assert!(newreno.goodput(4 * MEGABYTE) > RATE / 3, "{newreno:?}");
}

#[test]
fn grows_back_faster_than_reno_after_sparse_losses() {
    // A loss every 2,000 segments or so: each costs Reno half its window, regained a segment a round trip, and CUBIC 30%, regained along the cubic, or Reno's pace if that is faster.
    let path = || deep().losing(500, 7);
    let cubic = transfer(8 * MEGABYTE, path(), deep(), 30 * SECOND);
    let reno = transfer_with(
        true,
        Algorithm::Reno,
        8 * MEGABYTE,
        path(),
        deep(),
        30 * SECOND,
    );
    assert!(
        cubic.dropped.0 > 1 && cubic.dropped == reno.dropped,
        "{cubic:?}, {reno:?}"
    );
    assert_eq!(cubic.sender.timeouts, 0, "{cubic:?}");
    assert!(
        cubic.elapsed < reno.elapsed * 19 / 20,
        "{cubic:?}, {reno:?}"
    );
}

#[test]
fn grows_its_buffers_to_fill_a_long_path() {
    // 100 Mbit/s over 100 ms: a bandwidth-delay product of 1.25 MB, which 256 KiB buffers would cap at a fifth of the rate.
    let long = || Link {
        queue: 4 * MEGABYTE,
        ..Link::new(RATE, 10 * DELAY)
    };
    let transfer = transfer(32 * MEGABYTE, long(), long(), 30 * SECOND);
    // HyStart ends slow start before the queue overflows, a little short of the product, from where CUBIC probes gently: more than half the rate over 32 MiB, with nothing lost.
    assert_eq!(transfer.sender.retransmitted_segments, 0, "{transfer:?}");
    assert!(transfer.goodput(32 * MEGABYTE) > RATE / 2, "{transfer:?}");
    let (send, receive) = transfer.buffers;
    assert!(send > MEGABYTE && send <= BUFFER_LIMIT, "{transfer:?}");
    assert!(
        receive > 2 * MEGABYTE && receive <= BUFFER_LIMIT,
        "{transfer:?}"
    );
}

#[test]
fn completes_through_random_loss() {
    let lossy = deep().losing(10_000, 7);
    let transfer = transfer(
        2 * MEGABYTE,
        lossy.clone(),
        lossy.losing(10_000, 11),
        60 * SECOND,
    );
    assert!(
        transfer.dropped.0 > 0 && transfer.dropped.1 > 0,
        "{transfer:?}"
    );
}

/// Print each scenario's measurements, for the record: `cargo test -p base-kernel-net report -- --ignored --nocapture`.
#[test]
#[ignore]
fn report() {
    extern crate std;
    let long = |rate, delay| Link {
        queue: 8 * MEGABYTE,
        ..Link::new(rate, delay)
    };
    let scenarios: [(&str, usize, Link, Link); 9] = [
        ("clean, deep queue", 4 * MEGABYTE, deep(), deep()),
        ("one loss", MEGABYTE, deep().dropping(&[100]), deep()),
        (
            "four losses in a window",
            MEGABYTE,
            deep().dropping(&[100, 102, 104, 106]),
            deep(),
        ),
        ("shallow queue", 4 * MEGABYTE, shallow(), shallow()),
        (
            "1% random loss",
            2 * MEGABYTE,
            deep().losing(10_000, 7),
            deep().losing(10_000, 11),
        ),
        (
            "0.05% random loss",
            32 * MEGABYTE,
            deep().losing(500, 7),
            deep(),
        ),
        (
            "0.05% random loss, 20 ms",
            32 * MEGABYTE,
            Link::new(RATE, 2 * DELAY).losing(500, 7),
            Link::new(RATE, 2 * DELAY),
        ),
        (
            "100 Mbit/s, 100 ms",
            32 * MEGABYTE,
            long(RATE, 10 * DELAY),
            long(RATE, 10 * DELAY),
        ),
        (
            "1 Gbit/s, 20 ms",
            64 * MEGABYTE,
            long(10 * RATE, 2 * DELAY),
            long(10 * RATE, 2 * DELAY),
        ),
    ];
    let configurations = [
        ("NewReno", false, Algorithm::Reno),
        ("Reno, SACK", true, Algorithm::Reno),
        ("CUBIC, SACK", true, Algorithm::Cubic),
    ];
    for (name, bytes, forward, reverse) in scenarios {
        for (configuration, sack, algorithm) in configurations {
            let transfer = transfer_with(
                sack,
                algorithm,
                bytes,
                forward.clone(),
                reverse.clone(),
                300 * SECOND,
            );
            std::println!(
                "{name}, {configuration}: {} kB in {} ms, {} kB/s; dropped {:?}; {:?}",
                bytes / 1024,
                transfer.elapsed / MILLISECOND,
                transfer.goodput(bytes) / 1000,
                transfer.dropped,
                transfer.sender
            );
        }
    }
}
