// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026-2027, by Samuel Williams.

//! One connection's state machine (RFC 9293, section 3.10), with copying send and receive buffers.
//!
//! A connection does no I/O: `receive` takes a segment addressed to it, `transmit` emits the segments it has to send, and `poll` runs its timers, which `next_deadline` reports. Retransmission follows RFC 6298, with Karn's algorithm for round-trip samples, and a timeout at least `MINIMUM_VARIATION` beyond the smoothed round trip, as Linux's, and timestamps (RFC 7323), when both sides offer them, time retransmissions too and reject old duplicates (PAWS); congestion control is CUBIC (RFC 9438), or Reno's (RFC 5681), with an initial window of ten segments (RFC 6928), growing only while it limits what is sent (RFC 7661), by the bytes each acknowledgment acknowledges, in slow start all of them, as Linux grows, so that stretch acknowledgments grow it as fast as many, and slow start ends before it overflows a queue (HyStart, as Linux runs it); loss recovery is NewReno's (RFC 6582), or, when both sides offer selective acknowledgments (RFC 2018), follows the SACK scoreboard (RFC 6675); acknowledgments are delayed for at most `ACK_DELAY`, and every second full segment is acknowledged at once (RFC 1122, section 4.2.3.2). The buffers grow as the path needs, as Linux's do: the receive buffer by dynamic right-sizing, to twice what the application reads in a round trip, and the send buffer to twice the congestion window, up to `BUFFER_LIMIT`. Resets and SYNs in a synchronized state are checked as RFC 5961 describes. With keep-alive on, an idle connection probes its peer, and gives up on one that does not answer (RFC 1122, section 4.2.3.6).

use super::cubic::Cubic;
use super::header::SACK_BLOCKS;
use super::hystart::{self, HyStart};
use super::send_queue::{Fragment, SendQueue};
use super::{Flags, Header, Options, SackBlocks, Sequence, Timestamp};
use crate::Error;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::net::SocketAddr;

/// What a connection has sent and how it recovered from loss, for diagnosis and for measuring the stack's behavior. More may be counted later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Statistics {
    /// Segments carrying data, and those of them that carried data sent before; and their bytes.
    pub data_segments: u64,
    pub retransmitted_segments: u64,
    pub data_bytes: u64,
    pub retransmitted_bytes: u64,
    /// Retransmission timeouts with data in flight, and recoveries begun on duplicate acknowledgments.
    pub timeouts: u64,
    pub fast_recoveries: u64,
}

/// A timestamp option's length on every segment, with its padding.
const TIMESTAMP_LENGTH: usize = 12;
/// How long a peer's last timestamp stays valid for rejecting older ones (RFC 7323, section 5.5): 24 days.
const TIMESTAMP_LIFETIME: u64 = 24 * 24 * 3_600 * 1_000_000_000;
/// The timestamp clock's tick: a millisecond (RFC 7323, section 5.4, asks for one between a millisecond and a second).
const TIMESTAMP_TICK: u64 = 1_000_000;

/// The send and receive buffers' capacities at first, in bytes.
pub const BUFFER: usize = 256 * 1024;
/// The most the send and receive buffers grow to, in bytes, between Linux's default limits (`tcp_wmem`, 4 MiB, and `tcp_rmem`, 6 MiB) and a little beyond: a window for 100 Mbit/s over 300 ms, or 1 Gbit/s over 30 ms.
pub const BUFFER_LIMIT: usize = 8 * 1024 * 1024;
/// The segment size assumed of a peer that does not say (RFC 9293, section 3.7.1).
pub const DEFAULT_SEGMENT_SIZE: usize = 536;
/// The retransmission timeout before any round trip is measured (RFC 6298).
pub const INITIAL_TIMEOUT: u64 = 1_000_000_000;
/// The least the retransmission timeout exceeds the smoothed round trip by, whatever its variation, as Linux's `tcp_rto_min` bounds its mean deviation: on a steady path, where the variation falls to nothing, an acknowledgment a little late, as a delayed one is, does not time a segment out, which would cut the congestion window to a segment for nothing, and on a path of hundreds of milliseconds, for many round trips. RFC 6298's least timeout, a second, is conservative for a data center; this gives one of 200 ms there.
pub const MINIMUM_VARIATION: u64 = 200_000_000;
/// The greatest retransmission timeout, to which backing off doubles.
pub const MAXIMUM_TIMEOUT: u64 = 120_000_000_000;
/// How many times a SYN is sent before the connection gives up.
pub const SYN_ATTEMPTS: u32 = 6;
/// How many times unacknowledged data is retransmitted before the connection gives up.
pub const RETRANSMISSIONS: u32 = 15;
/// The longest an acknowledgment is delayed.
pub const ACK_DELAY: u64 = 40_000_000;
/// The longest an interactive connection's acknowledgment waits, once its reader has taken all the data, for the answer to carry it: an answer written at once does, and a peer waiting for the acknowledgment before it sends the rest of a request, as Nagle's algorithm makes a peer that writes it in pieces, waits no longer.
pub const ANSWER_DELAY: u64 = 1_000_000;
/// The most a connection receives, unacknowledged, in a batch of frames, before it acknowledges at once: as much as Linux's drivers merge into one segment (GRO), which Linux acknowledges as one, so that a sender whose window grows by the acknowledgment, not the bytes acknowledged, grows as it would.
pub const STRETCH_LIMIT: usize = 65_536;
/// How long a connection stays in TIME-WAIT, as on Linux.
pub const TIME_WAIT: u64 = 60_000_000_000;
/// How long a closed socket's connection waits in FIN-WAIT-2 for the peer's FIN, as Linux's `tcp_fin_timeout`.
pub const FIN_TIMEOUT: u64 = 60_000_000_000;
/// The least segment size taken from a peer, as on Linux: smaller ones would fragment the stream into tiny segments.
pub const MINIMUM_SEGMENT_SIZE: usize = 88;
/// How seldom a connection acknowledges segments that carry nothing it can accept, and challenges resets and SYNs (RFC 5961, section 7), as Linux's `tcp_invalid_ratelimit`.
pub const INVALID_ACK_INTERVAL: u64 = 500_000_000;
/// How many segments a new connection acknowledges at once, before it delays acknowledgments, as Linux's quick acknowledgments.
pub const QUICK_ACKS: u32 = 16;
/// How many window probes a closed socket's connection sends a peer that keeps its window closed, before it gives up, as Linux's `tcp_orphan_retries`.
pub const ORPHAN_PROBES: u32 = 8;
/// How long a connection with keep-alive on stays idle, hearing nothing from its peer, before it probes, as Linux's `tcp_keepalive_time`: two hours, the least default RFC 1122 allows (section 4.2.3.6).
pub const KEEPALIVE_TIME: u64 = 7_200_000_000_000;
/// How long between keep-alive probes, as Linux's `tcp_keepalive_intvl`.
pub const KEEPALIVE_INTERVAL: u64 = 75_000_000_000;
/// How many keep-alive probes go unanswered before the connection gives up, as Linux's `tcp_keepalive_probes`.
pub const KEEPALIVE_PROBES: u32 = 9;
/// How far beyond its capacity the receive buffer may hold data that the window offered, as rounding to the window's scale kept offers that the buffer's room fell short of, before offers are taken back: far more than a peer that sends whole segments makes it hold, a few scale steps.
const OVERFILL: usize = 64 * 1024;
/// The initial congestion window, in segments (RFC 6928).
const INITIAL_SEGMENTS: usize = 10;
/// The most out-of-order segments held for reassembly.
const OUT_OF_ORDER_LIMIT: usize = 64;
/// The most ranges the SACK scoreboard keeps: a peer's report of more is ignored, and the data recovered as without it.
const SCOREBOARD_LIMIT: usize = 128;
/// How many duplicate acknowledgments, or with SACK how many segments' worth of data beyond a hole, mean that it is lost (RFC 5681, RFC 6675's DupThresh).
const DUPLICATE_THRESHOLD: usize = 3;

/// How the congestion window grows, and how far it falls on a loss.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Algorithm {
    /// Reno (RFC 5681): by a segment a round trip, and to half; for tests, and the simulator's comparisons.
    #[cfg_attr(not(test), expect(dead_code, reason = "only tests choose Reno"))]
    Reno,
    /// CUBIC (RFC 9438), as Linux by default.
    Cubic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    SynSent,
    SynReceived,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
    Closed,
}

/// The receive window's shift that lets it describe `capacity` (RFC 7323, section 2.3).
fn shift_for(capacity: usize) -> u8 {
    let mut shift = 0;
    while shift < 14 && (usize::from(u16::MAX) << shift) < capacity {
        shift += 1;
    }
    shift
}

#[derive(Debug)]
pub struct Connection {
    pub local: SocketAddr,
    pub remote: SocketAddr,
    state: State,
    /// Why the connection failed, reported to reads and writes.
    error: Option<Error>,

    // Sending (RFC 9293, section 3.3.1).
    initial_send: Sequence,
    /// SND.UNA: the first unacknowledged sequence number. Once the SYN is acknowledged, `send_buffer` holds the data from here.
    unacknowledged: Sequence,
    /// SND.NXT: the next sequence number to send, which retransmission moves back.
    next: Sequence,
    /// The highest sequence number sent.
    high: Sequence,
    /// SND.WND, scaled.
    window: usize,
    /// The largest window the peer has offered.
    largest_window: usize,
    /// The end of the last short segment sent, for Nagle's algorithm, until it is acknowledged: forgotten then, so that it never falls half the sequence space behind, where it would read as ahead.
    short_end: Option<Sequence>,
    /// SND.WL1 and SND.WL2: the segment that last updated the window.
    window_sequence: Sequence,
    window_acknowledgment: Sequence,
    send_shift: u8,
    /// The largest segment to send: the peer's maximum, within the route's.
    segment_size: usize,
    /// The largest segment the route carries, offered to the peer.
    segment_limit: usize,
    /// The most to hand over in one emitted segment, for a device that cuts it into segments of `segment_size` (TCP segmentation offload); no more than one segment when zero or smaller.
    burst: usize,
    /// The segment sizes, at least and at most, the device cuts bursts into, if it limits them: a connection whose segment size is beyond them sends no bursts.
    burst_sizes: Option<(usize, usize)>,
    send_buffer: SendQueue,
    /// The send buffer's capacity: `BUFFER`, grown as far as the socket table grants towards `send_wanted`, twice the congestion window, as Linux's `tcp_sndbuf_expand`, so that a window's data can wait for acknowledgment while the next is written.
    send_capacity: usize,
    send_wanted: usize,
    /// Sending is shut down: a FIN follows the buffered data.
    fin_queued: bool,
    fin_sent: bool,

    // Receiving.
    receive_next: Sequence,
    receive_shift: u8,
    /// Whether the peer's SYN offered window scaling, so that ours may.
    scaling: bool,
    /// Whether this side offers timestamps, and whether both sides send them (RFC 7323, section 3); this side's clock's offset from the monotonic one, in ticks (`set_timestamp_offset`); and the peer's latest timestamp in sequence (TS.Recent), with when it was recorded, and the acknowledgment last sent (Last.ACK.sent), which decide which segments may update it (section 4.3).
    offer_timestamps: bool,
    timestamps: bool,
    timestamp_offset: u32,
    recent: u32,
    recent_at: u64,
    last_acknowledgment: Sequence,
    /// Whether this side offers selective acknowledgments, and whether both sides take them (RFC 2018, section 2).
    offer_sack: bool,
    sack: bool,
    receive_buffer: VecDeque<u8>,
    /// The receive buffer's capacity, which the window offers: `BUFFER`, grown as far as the socket table grants towards `receive_wanted`.
    receive_capacity: usize,
    /// The capacity dynamic right-sizing asks for, as Linux's `tcp_rcv_space_adjust`: twice what the application read in a round trip, and more while that grows.
    receive_wanted: usize,
    /// Bytes the application has read in all; when the current measurement of how fast it reads began, and the count then; and the most it has read in one.
    read_total: u64,
    space_since: (u64, u64),
    space: usize,
    /// The receiver's estimate of the round trip, by which it measures the application: from the echoes of its timestamps, or, without them, from how long a window takes to arrive, with the measurement under way, its end and its start; and the last echo used, so that each is used once.
    receive_round_trip: Option<u64>,
    window_mark: Option<(Sequence, u64)>,
    receive_echo: u32,
    /// Segments beyond `receive_next`, ordered, waiting for the gap before them to fill, with when each range last grew, counted by `holds`, which orders the SACK blocks that report them.
    out_of_order: Vec<(Sequence, VecDeque<u8>, u64)>,
    holds: u64,
    /// Where the peer's FIN is, once it has arrived, possibly out of order.
    fin_at: Option<Sequence>,
    fin_received: bool,
    read_shutdown: bool,

    // Acknowledging.
    ack_pending: bool,
    ack_deadline: Option<u64>,
    /// Bytes received since the last acknowledgment.
    unacknowledged_received: usize,
    /// The window last advertised, in bytes.
    advertised: usize,
    /// A reset to send, with this sequence number: in reply to an unacceptable acknowledgment, or to abort.
    reset: Option<Sequence>,

    // Timing (RFC 6298).
    retransmit_deadline: Option<u64>,
    timeout: u64,
    smoothed: Option<u64>,
    variation: u64,
    /// The least round trip measured, against which HyStart judges.
    least_round_trip: Option<u64>,
    /// The segment being timed: the acknowledgment that covers it, and when it was sent.
    sample: Option<(Sequence, u64)>,
    retransmissions: u32,
    /// Probe a closed window, to learn when it opens.
    probe: bool,
    /// Probes sent since the window closed.
    probes: u32,
    /// When an acknowledgment last answered a segment that carried nothing acceptable, or challenged one.
    last_invalid_ack: Option<u64>,
    /// Segments still to acknowledge at once.
    quick_acks: u32,
    /// Whether the connection answers what it receives, as a server answers requests, so that its acknowledgments wait for the answers, which carry them, as Linux's ping-pong mode: entered when it sends new data within `ACK_DELAY` of receiving some, and left when an acknowledgment it delayed is due unanswered.
    interactive: bool,
    /// When data last arrived in order.
    data_received_at: Option<u64>,
    /// Whether the reader of an interactive connection took all the data, whose acknowledgment then waits for the answer for no longer than `ANSWER_DELAY` from the next transmission.
    awaiting_answer: bool,

    // Congestion control.
    algorithm: Algorithm,
    cubic: Cubic,
    hystart: HyStart,
    congestion_window: usize,
    threshold: usize,
    /// The highest sequence number sent when a timeout last went back, until it is acknowledged: slow start grows by a segment at most an acknowledgment until then (RFC 3465, section 2.3), since the acknowledgment that fills the hole may acknowledge most of the flight sent before, which would grow the window at once to the threshold, its bytes sent in one burst.
    timed_out_to: Option<Sequence>,
    /// Bytes acknowledged in Reno's congestion avoidance towards its next segment of window (RFC 3465, section 2.1).
    avoided: usize,
    /// Whether the congestion window limited what was last sent, without which it does not grow (RFC 7661; RFC 9438, section 5.8).
    congestion_limited: bool,
    duplicates: u32,
    /// The highest sequence number sent when fast recovery began.
    recovery: Option<Sequence>,
    /// The highest sequence number sent when recovery or a timeout last began, below which duplicate acknowledgments start no new recovery (RFC 6582, section 3.2); forgotten once acknowledged, so that it never falls half the sequence space behind.
    recover: Option<Sequence>,
    /// Retransmit the first unacknowledged segment at once.
    retransmit_first: bool,
    /// The scoreboard (RFC 6675): what the peer has selectively acknowledged beyond `unacknowledged`, as disjoint ranges in order, each from its first sequence number to the one after its last.
    sacked: Vec<(Sequence, Sequence)>,
    /// HighRxt: where the last retransmission in recovery ended, below which holes are not sent again.
    retransmitted_to: Sequence,

    statistics: Statistics,

    // Closing.
    close_deadline: Option<u64>,
    orphaned: bool,
    nodelay: bool,

    // Keep-alive.
    keepalive: bool,
    /// When the connection last heard from its peer, or keep-alive was turned on, from which it counts the time idle.
    idle_since: u64,
    /// Probes sent since it last heard from its peer, and whether one is yet to go.
    keepalive_probes: u32,
    keepalive_due: bool,
}

impl Connection {
    fn new(
        local: SocketAddr,
        remote: SocketAddr,
        initial_send: Sequence,
        segment_limit: usize,
    ) -> Self {
        Self {
            local,
            remote,
            state: State::Closed,
            error: None,
            initial_send,
            unacknowledged: initial_send,
            next: initial_send,
            high: initial_send,
            window: 0,
            largest_window: 0,
            short_end: None,
            window_sequence: Sequence(0),
            window_acknowledgment: Sequence(0),
            send_shift: 0,
            segment_size: segment_limit.min(DEFAULT_SEGMENT_SIZE),
            segment_limit,
            burst: 0,
            burst_sizes: None,
            send_buffer: SendQueue::default(),
            send_capacity: BUFFER,
            send_wanted: BUFFER,
            fin_queued: false,
            fin_sent: false,
            receive_next: Sequence(0),
            receive_shift: shift_for(BUFFER_LIMIT),
            scaling: false,
            offer_timestamps: true,
            timestamps: false,
            timestamp_offset: 0,
            recent: 0,
            recent_at: 0,
            last_acknowledgment: Sequence(0),
            offer_sack: true,
            sack: false,
            receive_buffer: VecDeque::new(),
            receive_capacity: BUFFER,
            receive_wanted: BUFFER,
            read_total: 0,
            space_since: (0, 0),
            space: 0,
            receive_round_trip: None,
            window_mark: None,
            receive_echo: 0,
            out_of_order: Vec::new(),
            holds: 0,
            fin_at: None,
            fin_received: false,
            read_shutdown: false,
            ack_pending: false,
            ack_deadline: None,
            unacknowledged_received: 0,
            advertised: 0,
            reset: None,
            retransmit_deadline: None,
            timeout: INITIAL_TIMEOUT,
            smoothed: None,
            variation: 0,
            least_round_trip: None,
            sample: None,
            retransmissions: 0,
            probe: false,
            probes: 0,
            last_invalid_ack: None,
            quick_acks: QUICK_ACKS,
            interactive: false,
            data_received_at: None,
            awaiting_answer: false,
            algorithm: Algorithm::Cubic,
            cubic: Cubic::default(),
            hystart: HyStart::default(),
            congestion_window: INITIAL_SEGMENTS * segment_limit.min(DEFAULT_SEGMENT_SIZE),
            threshold: usize::MAX,
            timed_out_to: None,
            avoided: 0,
            congestion_limited: false,
            duplicates: 0,
            recovery: None,
            recover: None,
            retransmit_first: false,
            sacked: Vec::new(),
            retransmitted_to: initial_send,
            statistics: Statistics::default(),
            close_deadline: None,
            orphaned: false,
            nodelay: false,
            keepalive: false,
            idle_since: 0,
            keepalive_probes: 0,
            keepalive_due: false,
        }
    }

    /// Open a connection from `local` to `remote`, over a route that carries segments of at most `segment_limit` bytes: `transmit` sends the SYN.
    pub fn connect(
        local: SocketAddr,
        remote: SocketAddr,
        initial_send: Sequence,
        segment_limit: usize,
    ) -> Self {
        Self {
            state: State::SynSent,
            ..Self::new(local, remote, initial_send, segment_limit)
        }
    }

    /// Answer a listener's SYN: `transmit` sends the SYN-ACK.
    pub fn accept(
        local: SocketAddr,
        remote: SocketAddr,
        syn: &Header,
        initial_send: Sequence,
        segment_limit: usize,
        now: u64,
    ) -> Self {
        let mut connection = Self {
            state: State::SynReceived,
            ..Self::new(local, remote, initial_send, segment_limit)
        };
        connection.synchronize(syn, now);
        connection
    }

    /// Take the peer's SYN: its initial sequence number, window, segment size and window scaling.
    fn synchronize(&mut self, syn: &Header, now: u64) {
        self.receive_next = syn.sequence + 1;
        self.window = usize::from(syn.window);
        self.largest_window = self.window;
        self.window_sequence = syn.sequence;
        self.window_acknowledgment = syn.acknowledgment;
        let peer = syn
            .options
            .maximum_segment_size
            .map_or(DEFAULT_SEGMENT_SIZE, usize::from);
        self.segment_size = peer.max(MINIMUM_SEGMENT_SIZE).min(self.segment_limit);
        // Timestamps are sent only if both sides offer them, and take room from every segment's payload.
        if let Some(timestamp) = syn.options.timestamp.filter(|_| self.offer_timestamps) {
            self.timestamps = true;
            self.recent = timestamp.value;
            self.recent_at = now;
            self.segment_size -= TIMESTAMP_LENGTH;
        }
        self.sack = self.offer_sack && syn.options.sack_permitted;
        self.congestion_window = INITIAL_SEGMENTS * self.segment_size;
        // Both sides scale only if both offer to (RFC 7323, section 2.2).
        self.scaling = syn.options.window_scale.is_some();
        match syn.options.window_scale {
            Some(shift) => self.send_shift = shift.min(14),
            None => self.receive_shift = 0,
        }
    }

    /// Offset this side's timestamp clock by `offset` ticks, before the connection sends anything: a keyed hash of its addresses, so that timestamps reveal nothing of the machine's clock, and its connections' clocks cannot be compared (RFC 7323, section 7), as `TcpSockets` sets it.
    pub fn set_timestamp_offset(&mut self, offset: u32) {
        self.timestamp_offset = offset;
    }

    /// What the connection has sent, and how it recovered from loss.
    pub fn statistics(&self) -> Statistics {
        self.statistics
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn error(&self) -> Option<Error> {
        self.error
    }

    /// Let one emitted segment carry up to `bytes`, for a device that cuts it into segments of `segment_size` before sending them, each with the same header but its own sequence number, and with PSH and FIN only on the last.
    pub fn set_burst(&mut self, bytes: usize) {
        self.burst = bytes;
    }

    /// Send bursts only while the connection's segment size is at least the first of `sizes` and at most the second, as the device that cuts them requires; or at any size, if `None`.
    pub fn set_burst_sizes(&mut self, sizes: Option<(usize, usize)>) {
        self.burst_sizes = sizes;
    }

    /// The size of the segments sent, which an emitted segment longer than it is cut into.
    pub fn segment_size(&self) -> usize {
        self.segment_size
    }

    pub fn set_nodelay(&mut self, nodelay: bool) {
        self.nodelay = nodelay;
    }

    pub fn nodelay(&self) -> bool {
        self.nodelay
    }

    /// Turn keep-alive on or off at `now`: on, the connection probes its peer once idle for `KEEPALIVE_TIME` from now or from when it last heard from it, whichever is later.
    pub fn set_keepalive(&mut self, keepalive: bool, now: u64) {
        if keepalive && !self.keepalive {
            self.idle_since = self.idle_since.max(now);
            self.keepalive_probes = 0;
        }
        self.keepalive = keepalive;
    }

    pub fn keepalive(&self) -> bool {
        self.keepalive
    }

    /// When keep-alive next probes, or gives up: while it is on, the connection synchronized and idle, with nothing in flight or waiting to be sent, whose loss the retransmission timer would notice instead; `KEEPALIVE_TIME` after it last heard from its peer, and `KEEPALIVE_INTERVAL` after each probe.
    fn keepalive_deadline(&self) -> Option<u64> {
        (self.keepalive
            && matches!(
                self.state,
                State::Established | State::CloseWait | State::FinWait2
            )
            && self.high == self.unacknowledged
            && self.send_buffer.is_empty())
        .then(|| {
            self.idle_since + KEEPALIVE_TIME + u64::from(self.keepalive_probes) * KEEPALIVE_INTERVAL
        })
    }

    /// Whether the handshake has finished: `Ok(false)` while it continues, the error if it failed.
    pub fn connected(&self) -> Result<bool, Error> {
        match (self.error, self.state) {
            (Some(error), _) => Err(error),
            (None, State::SynSent | State::SynReceived) => Ok(false),
            (None, _) => Ok(true),
        }
    }

    /// Whether the connection has finished, with nothing left to send: its socket's table entry may go.
    pub fn is_finished(&self) -> bool {
        self.state == State::Closed && self.reset.is_none()
    }

    /// Whether the connection has been closed by its socket, and lives on only to finish its exchange.
    pub fn is_orphaned(&self) -> bool {
        self.orphaned
    }

    fn receive_window(&self) -> usize {
        self.receive_capacity
            .saturating_sub(self.receive_buffer.len())
    }

    /// How much more buffer the connection asks for than it has: receive buffer for dynamic right-sizing, and send buffer for its congestion window.
    pub fn growth(&self) -> usize {
        self.receive_wanted - self.receive_capacity + self.send_wanted - self.send_capacity
    }

    /// Grow the buffers by `bytes` in all, which the socket table grants from its budget, the receive buffer first; asking for no more until they want more again.
    pub fn grant(&mut self, bytes: usize) {
        let receive = bytes.min(self.receive_wanted - self.receive_capacity);
        self.receive_capacity += receive;
        self.send_capacity += (bytes - receive).min(self.send_wanted - self.send_capacity);
        self.receive_wanted = self.receive_capacity;
        self.send_wanted = self.send_capacity;
    }

    /// How far the buffers have grown beyond `BUFFER` each, which counts against the socket table's budget.
    pub fn grown(&self) -> usize {
        self.receive_capacity + self.send_capacity - 2 * BUFFER
    }

    /// What is left of the window the last acknowledgment offered, whose right edge never moves back (RFC 9293, section 3.8.6.2.2), though data arriving, or rounding the window to its scale, would move it: a sender may have filled it already, and a window taken back from under it would refuse that data, and then, closed, its acknowledgments, whose sequence numbers lie beyond. Kept, as Linux keeps it, even beyond the receive buffer's end; unless the buffer already holds `OVERFILL` beyond it, which only a peer that sends tiny segments to make the edge creep, a scale's step at a time, could make it hold.
    fn promised(&self) -> usize {
        let edge = self.last_acknowledgment + self.advertised as u32;
        if self.advertised > 0
            && edge > self.receive_next
            && self.receive_buffer.len() < self.receive_capacity + OVERFILL
        {
            (edge - self.receive_next) as usize
        } else {
            0
        }
    }

    /// The window that segments may fill: the room in the receive buffer, or, if more, what is left of the window offered.
    fn offered(&self) -> usize {
        self.receive_window().max(self.promised())
    }

    /// The window field for a segment whose windows are shifted by `shift`: the room in the receive buffer, rounded down to the scale; unless that would take back some of what was offered, when what is left of that is, rounded up, as Linux's `tcp_select_window`.
    fn window_field(&self, shift: u8) -> usize {
        let kept = self.promised().div_ceil(1 << shift);
        (self.receive_window() >> shift)
            .max(kept)
            .min(usize::from(u16::MAX))
    }

    /// A sample of the round trip, as the receiver sees it: one measured by a window's arrival only bounds it from above, so only a smaller one is taken, as on Linux (`tcp_rcv_rtt_update`).
    fn sample_receive(&mut self, round_trip: u64, by_window: bool) {
        self.receive_round_trip = Some(match self.receive_round_trip {
            None => round_trip,
            Some(estimate) if by_window => estimate.min(round_trip),
            Some(estimate) => (7 * estimate + round_trip) / 8,
        });
    }

    /// Measure the receiver's round trip as data arrives in order at `now`, in a segment of `length` bytes with `segment`'s timestamp: by the echo of this side's timestamp in a full segment, which the peer sent on the acknowledgment that carried it; or, without timestamps, by how long a window takes to arrive, which is at least a round trip.
    fn measure_receive(&mut self, segment: &Header, length: usize, now: u64) {
        if let Some(timestamp) = segment.options.timestamp.filter(|_| self.timestamps) {
            let ticks = self.timestamp(now).wrapping_sub(timestamp.echo);
            if timestamp.echo != 0
                && timestamp.echo != self.receive_echo
                && length >= self.segment_size
                && (ticks as i32) >= 0
                && u64::from(ticks) * TIMESTAMP_TICK <= MAXIMUM_TIMEOUT
            {
                self.receive_echo = timestamp.echo;
                // Under a tick is a tick, as on Linux.
                self.sample_receive(u64::from(ticks.max(1)) * TIMESTAMP_TICK, false);
            }
            return;
        }
        match self.window_mark {
            Some((end, start)) if self.receive_next >= end => {
                self.sample_receive(now.saturating_sub(start), true)
            }
            Some(_) => return,
            None => {}
        }
        self.window_mark = Some((self.receive_next + self.receive_window() as u32, now));
    }

    /// Dynamic right-sizing (Linux's `tcp_rcv_space_adjust`): once a round trip, measure how much the application read; if more than ever before, want a buffer of twice that and a margin of segments, so that a sender in slow start can double its window, and more in proportion as the rate grew.
    fn adjust_receive_space(&mut self, now: u64) {
        // Until the receiver has a round trip, nothing is measured: what was read before it does not count towards the first.
        let Some(round_trip) = self.receive_round_trip else {
            self.space_since = (now, self.read_total);
            return;
        };
        if now.saturating_sub(self.space_since.0) < round_trip {
            return;
        }
        let read = (self.read_total - self.space_since.1) as usize;
        if read > self.space {
            let mut wanted = 2 * read + 16 * self.segment_size;
            // Saturating: a peer can stretch the round trip measured, by when it sends segments without timestamps, so that what is read in one may be any amount; and only up to `BUFFER_LIMIT` counts.
            if let Some(more) = (2 * wanted.min(BUFFER_LIMIT))
                .saturating_mul(read - self.space)
                .checked_div(self.space)
            {
                wanted = wanted.saturating_add(more);
            }
            self.receive_wanted = self.receive_wanted.max(wanted.min(BUFFER_LIMIT));
            self.space = read;
        }
        self.space_since = (now, self.read_total);
    }

    // Reading and writing.

    /// Whether a read would not wait: data is buffered, the peer has finished sending, reading is shut down, or the connection failed.
    pub fn readable(&self) -> bool {
        !self.receive_buffer.is_empty()
            || self.fin_received
            || self.read_shutdown
            || self.state == State::Closed
    }

    /// Copy buffered data into `buffers` in turn, consuming it unless `peek`. Returns 0 at the end of the peer's data, or once reading is shut down, and `WouldBlock` with nothing buffered yet.
    pub fn read<'a>(
        &mut self,
        buffers: impl IntoIterator<Item = &'a mut [u8]>,
        peek: bool,
    ) -> Result<usize, Error> {
        if let Some(nothing) = self.nothing_to_read() {
            return nothing;
        }
        let mut copied = 0;
        for buffer in buffers {
            let length = buffer.len().min(self.receive_buffer.len() - copied);
            // The bytes from `copied`, of the buffer's two slices.
            let (front, back) = self.receive_buffer.as_slices();
            let (start, end) = (copied, copied + length);
            let first = &front[start.min(front.len())..end.min(front.len())];
            let second = &back[start.saturating_sub(front.len())..end.saturating_sub(front.len())];
            buffer[..first.len()].copy_from_slice(first);
            buffer[first.len()..length].copy_from_slice(second);
            copied += length;
            if copied == self.receive_buffer.len() {
                break;
            }
        }
        if !peek {
            self.consume(copied);
        }
        Ok(copied)
    }

    /// Lend the buffered data to `take`, which returns how many of the bytes it took, and consume those. If it takes all it is given, it is lent what follows. So a reader can put the data where it likes, such as in memory that is not initialized. Otherwise as `read`.
    pub fn read_with(&mut self, mut take: impl FnMut(&[u8]) -> usize) -> Result<usize, Error> {
        if let Some(nothing) = self.nothing_to_read() {
            return nothing;
        }
        let mut taken = 0;
        let (front, back) = self.receive_buffer.as_slices();
        for bytes in [front, back] {
            if !bytes.is_empty() {
                let count = take(bytes);
                assert!(count <= bytes.len(), "took more than it was lent");
                taken += count;
                if count < bytes.len() {
                    break;
                }
            }
        }
        self.consume(taken);
        Ok(taken)
    }

    /// What a read returns if no data is there for it, or reading is shut down.
    fn nothing_to_read(&self) -> Option<Result<usize, Error>> {
        if self.read_shutdown {
            return Some(Ok(0));
        }
        if !self.receive_buffer.is_empty() {
            return None;
        }
        Some(match self.error {
            Some(error) => Err(error),
            None if self.fin_received || self.state == State::Closed => Ok(0),
            None => Err(Error::WouldBlock),
        })
    }

    /// Drop the first `count` bytes of the buffered data, which a read has taken.
    fn consume(&mut self, count: usize) {
        self.receive_buffer.drain(..count);
        self.read_total += count as u64;
        // Advertise the opened window once it has grown enough to be worth a segment (RFC 1122, section 4.2.3.3); and, as Linux does, acknowledge at once data whose acknowledgment was delayed once the reader has taken it all, since the sender may be waiting for it, unless the connection is interactive, when the reader's answer will carry the acknowledgment.
        let opened = self.receive_window() - self.advertised.min(self.receive_window())
            >= (BUFFER / 2).min(self.segment_size);
        let drained = self.receive_buffer.is_empty() && self.ack_deadline.is_some();
        if opened || (drained && !self.interactive) {
            self.ack_pending = true;
        } else if drained {
            self.awaiting_answer = true;
        }
    }

    /// Whether a write would not wait: the send buffer has room, or writing would fail.
    pub fn writable(&self) -> bool {
        match self.state {
            _ if self.error.is_some() || self.fin_queued => true,
            State::SynSent | State::SynReceived => false,
            State::Established | State::CloseWait => self.send_buffer.len() < self.send_capacity,
            _ => true,
        }
    }

    /// Whether `length` bytes of owned output could be taken for sending whole, as `adopt` takes them: the connection open for writing, as `write` asks, with room for them all.
    pub fn can_adopt(&self, length: usize) -> bool {
        self.takes_output().is_ok() && length <= self.send_room()
    }

    /// Whether the connection takes output now, as `write` asks: open, and not shut down for writing; `WouldBlock` while connecting.
    fn takes_output(&self) -> Result<(), Error> {
        if let Some(error) = self.error {
            return Err(error);
        }
        match self.state {
            _ if self.fin_queued => Err(Error::BrokenPipe),
            State::SynSent | State::SynReceived => Err(Error::WouldBlock),
            State::Established | State::CloseWait => Ok(()),
            _ => Err(Error::BrokenPipe),
        }
    }

    /// Take `owner`'s bytes for sending without copying them, as `can_adopt` allows: the owner is released, through `take_released`, once they are acknowledged and no device holds them.
    pub fn adopt(&mut self, owner: super::sockets::Owner) {
        debug_assert!(self.can_adopt(owner.bytes().len()));
        self.send_buffer.adopt(owner);
    }

    /// Give up the output not yet acknowledged, as a connection going away does: the chunks of owners a device still holds, to `held` (see `SendQueue::give_up_held`).
    pub(crate) fn discard_sending(
        &mut self,
        held: &mut Vec<alloc::sync::Arc<super::send_queue::Chunk>>,
    ) {
        self.send_buffer.free();
        self.send_buffer.give_up_held(held);
    }

    /// Hand the owners of adopted output that are released to `released`.
    pub fn take_released(&mut self, released: &mut Vec<super::sockets::Owner>) {
        self.send_buffer.take_released(released);
    }

    /// Buffer what fits of the concatenation of `pieces` for sending, returning how much. `WouldBlock` while connecting or when the buffer is full.
    pub fn write<'a>(
        &mut self,
        pieces: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<usize, Error> {
        self.takes_output()?;
        let room = self.send_room();
        if room == 0 {
            return Err(Error::WouldBlock);
        }
        let mut written = 0;
        for piece in pieces {
            let length = piece.len().min(room - written);
            self.send_buffer.extend(&piece[..length]);
            written += length;
            if written == room {
                break;
            }
        }
        Ok(written)
    }

    /// Room in the send buffer.
    pub fn send_room(&self) -> usize {
        self.send_capacity.saturating_sub(self.send_buffer.len())
    }

    /// Send a FIN after the buffered data. Before the handshake has finished, a connection being opened is abandoned.
    pub fn shutdown_write(&mut self) {
        match self.state {
            State::SynSent => {
                self.error.get_or_insert(Error::NotConnected);
                self.close_now();
            }
            State::Established => self.state = State::FinWait1,
            State::CloseWait => self.state = State::LastAck,
            _ => {}
        }
        self.fin_queued = true;
    }

    /// Read no more: reads return 0 from now on.
    pub fn shutdown_read(&mut self) {
        self.read_shutdown = true;
    }

    /// The socket is closing, and will close the connection once its owned output has been copied: from now on, the connection resets on new data, and probes a closed window only so often.
    pub fn orphan(&mut self) {
        self.orphaned = true;
    }

    /// The socket is closing: finish sending and exchange FINs without it, or reset the connection if data it never read remains (RFC 2525, section 2.17), or the handshake is unfinished.
    pub fn close(&mut self, now: u64) {
        self.orphaned = true;
        if !self.receive_buffer.is_empty()
            || matches!(self.state, State::SynSent | State::SynReceived)
        {
            self.abort();
            return;
        }
        self.shutdown_write();
        if self.state == State::FinWait2 {
            self.close_deadline = Some(now + FIN_TIMEOUT);
        }
    }

    /// Reset the connection, telling the peer if it is synchronized.
    pub fn abort(&mut self) {
        if matches!(
            self.state,
            State::SynReceived
                | State::Established
                | State::FinWait1
                | State::FinWait2
                | State::CloseWait
        ) {
            // The highest sequence number sent, which a peer that has received everything expects (RFC 5961, section 3).
            self.reset = Some(self.high);
        }
        self.close_now();
    }

    fn close_now(&mut self) {
        self.state = State::Closed;
        self.retransmit_deadline = None;
        self.ack_deadline = None;
        self.awaiting_answer = false;
        self.close_deadline = None;
        self.ack_pending = false;
        self.release_sending();
    }

    /// Free the memory that sending and reassembly hold, which a connection that is done with them needs no more.
    fn release_sending(&mut self) {
        self.send_buffer.free();
        self.out_of_order = Vec::new();
    }

    fn enter_time_wait(&mut self, now: u64) {
        self.state = State::TimeWait;
        self.close_deadline = Some(now + TIME_WAIT);
        self.retransmit_deadline = None;
        self.release_sending();
    }

    /// Acknowledge a segment that carried nothing acceptable, or challenge one, unless one was acknowledged so recently (RFC 5961, section 7): two sides out of step must not answer each other's acknowledgments forever.
    fn acknowledge_invalid(&mut self, now: u64) {
        if self
            .last_invalid_ack
            .is_none_or(|last| now < last || now - last >= INVALID_ACK_INTERVAL)
        {
            self.ack_pending = true;
            self.last_invalid_ack = Some(now);
        }
    }

    /// Whether what arrived is to be acknowledged now, rather than with the rest of a batch of frames (`TcpSockets::defer_transmissions`): while data is held beyond a gap, each segment, alone, so that a sender counting duplicate acknowledgments learns of the loss (RFC 5681, section 4.2); and once `STRETCH_LIMIT` bytes are unacknowledged.
    pub fn acknowledges_at_once(&self) -> bool {
        !self.out_of_order.is_empty() || self.unacknowledged_received >= STRETCH_LIMIT
    }

    /// Whether a SYN may reopen this connection's addresses: a SYN beyond its sequence numbers, while it waits out TIME-WAIT (RFC 6191).
    // SECURITY: The SYN's sequence number may be any, and is ordered against `receive_next`, which compares numbers only within half the sequence space: one fewer than 2^31 beyond it is beyond it, and one exactly 2^31 away is not, which is safe, as that SYN is refused as one behind is, and the connection waits out TIME-WAIT.
    pub fn accepts_new_syn(&self, segment: &Header) -> bool {
        self.state == State::TimeWait
            && segment.flags.contains(Flags::SYN)
            && !segment.flags.contains(Flags::ACK)
            && segment.sequence > self.receive_next
    }

    // Receiving segments.

    /// Whether a segment of `length` from `sequence` overlaps the receive window (RFC 9293, section 3.10.7.4).
    fn acceptable(&self, sequence: Sequence, length: usize) -> bool {
        let window = self.offered();
        let end = self.receive_next + window as u32;
        match (length, window) {
            (0, 0) => sequence == self.receive_next,
            (0, _) => sequence.within(self.receive_next, end),
            (_, 0) => false,
            _ => {
                sequence.within(self.receive_next, end)
                    || (sequence + (length as u32 - 1)).within(self.receive_next, end)
            }
        }
    }

    /// Handle a segment for this connection, received at `now`.
    pub fn receive(&mut self, segment: &Header, payload: &[u8], now: u64) {
        let flags = segment.flags;
        match self.state {
            // A closed connection whose socket is still open answers with a reset (RFC 9293, section 3.10.7.1).
            State::Closed => {
                if flags.contains(Flags::ACK) && !flags.contains(Flags::RST) {
                    self.reset = Some(segment.acknowledgment);
                }
                return;
            }
            State::SynSent => return self.receive_in_syn_sent(segment, now),
            // The peer sent its SYN again: the SYN-ACK was lost.
            State::SynReceived
                if flags.contains(Flags::SYN)
                    && !flags.contains(Flags::ACK)
                    && segment.sequence + 1 == self.receive_next =>
            {
                self.next = self.initial_send;
                // Karn's algorithm: an acknowledgment of a retransmission is ambiguous.
                self.sample = None;
                return;
            }
            _ => {}
        }
        let length = payload.len()
            + usize::from(flags.contains(Flags::SYN))
            + usize::from(flags.contains(Flags::FIN));
        // Protection against wrapped sequence numbers (RFC 7323, section 5.3), before the sequence number is judged: a segment whose timestamp is older than the peer's latest is an old duplicate, unless that latest is too old to compare with; a reset is judged by its sequence number alone. A segment without a timestamp is taken, as Linux takes it, though section 3.2 would drop it.
        if let Some(timestamp) = segment.options.timestamp.filter(|_| self.timestamps)
            && self.recent_valid(now)
            && (timestamp.value.wrapping_sub(self.recent) as i32) < 0
            && !flags.contains(Flags::RST)
        {
            if length > 0 {
                self.ack_pending = true;
            } else {
                self.acknowledge_invalid(now);
            }
            return;
        }
        if !self.acceptable(segment.sequence, length) {
            if !flags.contains(Flags::RST) {
                // A closed window accepts no data, but must still take acknowledgments (RFC 9293, section 3.10.7.4).
                if self.receive_window() == 0
                    && segment.sequence == self.receive_next
                    && flags.contains(Flags::ACK)
                    && !flags.contains(Flags::SYN)
                    && self.state != State::SynReceived
                {
                    self.receive_acknowledgment(segment, payload, now);
                }
                // A FIN sent again: the peer did not hear the acknowledgment, which TIME-WAIT is there to repeat.
                if self.state == State::TimeWait && flags.contains(Flags::FIN) {
                    self.close_deadline = Some(now + TIME_WAIT);
                }
                // Data, a SYN or a FIN out of the window is answered at once, so that its sender learns where this side is; a segment carrying nothing, such as a window probe, only so often.
                if length > 0 {
                    self.ack_pending = true;
                } else {
                    self.acknowledge_invalid(now);
                }
            }
            return;
        }
        if flags.contains(Flags::RST) {
            // Only a reset at exactly the next sequence number is believed; others in the window are challenged (RFC 5961, section 3).
            if segment.sequence == self.receive_next {
                self.reset_by_peer();
            } else {
                self.acknowledge_invalid(now);
            }
            return;
        }
        if flags.contains(Flags::SYN) {
            // A challenge acknowledgment (RFC 5961, section 4).
            self.acknowledge_invalid(now);
            return;
        }
        if !flags.contains(Flags::ACK) {
            return;
        }
        if self.state == State::SynReceived {
            // SECURITY: Exact, though it orders the peer's number (`receive_acknowledgment`).
            if !(segment.acknowledgment > self.unacknowledged
                && segment.acknowledgment <= self.high)
            {
                self.reset = Some(segment.acknowledgment);
                return;
            }
            self.state = if self.fin_queued {
                State::FinWait1
            } else {
                State::Established
            };
        }
        if !self.receive_acknowledgment(segment, payload, now) || self.state == State::Closed {
            return;
        }
        // The timestamp of an accepted segment that reaches the window's left edge is the latest, which acknowledgments echo (section 4.3), as long as it is no older than the last, or that has expired.
        // SECURITY: Exact while acknowledgments are sent, though it orders the peer's number (`receive_acknowledgment`).
        if let Some(timestamp) = segment.options.timestamp.filter(|_| self.timestamps)
            && segment.sequence <= self.last_acknowledgment
            && (!self.recent_valid(now) || (timestamp.value.wrapping_sub(self.recent) as i32) >= 0)
        {
            self.recent = timestamp.value;
            self.recent_at = now;
        }
        self.receive_payload(segment, payload, now);
    }

    fn receive_in_syn_sent(&mut self, segment: &Header, now: u64) {
        let flags = segment.flags;
        let acknowledgment = segment.acknowledgment;
        // SECURITY: Exact, though it orders the peer's number (`receive_acknowledgment`).
        let acceptable = acknowledgment > self.initial_send && acknowledgment <= self.high;
        if flags.contains(Flags::ACK) && !acceptable {
            if !flags.contains(Flags::RST) {
                self.reset = Some(acknowledgment);
            }
            return;
        }
        if flags.contains(Flags::RST) {
            if flags.contains(Flags::ACK) {
                self.error = Some(Error::ConnectionRefused);
                self.close_now();
            }
            return;
        }
        if !flags.contains(Flags::SYN) {
            return;
        }
        self.synchronize(segment, now);
        self.idle_since = now;
        self.ack_pending = true;
        if flags.contains(Flags::ACK) {
            let echo = segment
                .options
                .timestamp
                .filter(|_| self.timestamps)
                .map(|timestamp| timestamp.echo);
            self.acknowledge(acknowledgment, echo, now);
            self.state = State::Established;
        } else {
            // Both sides opened at once: answer with a SYN-ACK.
            self.state = State::SynReceived;
            self.next = self.initial_send;
        }
    }

    /// Take `acknowledgment`, which is beyond `unacknowledged` and at most `high`: release acknowledged data, time the round trip, and restart or stop the retransmission timer. Returns how many sequence numbers it acknowledged.
    fn acknowledge(&mut self, acknowledgment: Sequence, echo: Option<u32>, now: u64) -> usize {
        let acknowledged = (acknowledgment - self.unacknowledged) as usize;
        let data = acknowledged.min(self.send_buffer.len());
        self.send_buffer.drain(data);
        self.unacknowledged = acknowledgment;
        self.next = self.next.max(acknowledgment);
        // Ranges the cumulative acknowledgment reaches are behind it, or, if it stops within one, given up by the peer (RFC 2018, section 8), to be sent again as any unacknowledged data.
        let behind = self
            .sacked
            .partition_point(|&(start, _)| start <= acknowledgment);
        self.sacked.drain(..behind);
        self.retransmitted_to = self.retransmitted_to.max(acknowledgment);
        self.short_end = self.short_end.filter(|&end| end > acknowledgment);
        if self
            .recover
            .is_some_and(|recover| acknowledgment >= recover)
        {
            self.recover = None;
        }
        if let Some((end, sent)) = self.sample
            && acknowledgment >= end
        {
            // A clock that went backwards measures nothing.
            self.measure(now.saturating_sub(sent));
            self.sample = None;
        } else if let Some(echo) = echo
            && self.retransmissions > 0
            && echo != 0
        {
            // After a retransmission, which Karn's algorithm leaves unmeasured, the timestamp the acknowledgment echoes says which transmission it answers (RFC 7323, section 4): unless it is zero, as a peer that echoes nothing sends, or from beyond this side's clock or the longest timeout, which no echo of its own could be.
            let ticks = self.timestamp(now).wrapping_sub(echo);
            let round_trip = u64::from(ticks) * TIMESTAMP_TICK;
            if (ticks as i32) >= 0 && round_trip <= MAXIMUM_TIMEOUT {
                self.measure(round_trip);
            }
        }
        self.retransmissions = 0;
        self.timeout = self.base_timeout();
        self.retransmit_deadline = (self.high != self.unacknowledged).then(|| now + self.timeout);
        acknowledged
    }

    /// Grow the congestion window for an acknowledgment of `acknowledged` bytes, outside recovery, if it limited what was sent: in slow start by what was acknowledged, up to the threshold, and beyond by the algorithm's increase, for the bytes acknowledged. Not by a segment an acknowledgment at most in slow start, as RFC 5681, section 3.1, has it, with RFC 3465's limit, but by all that it acknowledges, as Linux grows: a peer that receives segmentation offload's bursts coalesced (GRO), or acknowledges every few segments, acknowledges a round's flight in a few stretch acknowledgments, or one, with which a window grown a segment each would grow linearly, by a segment a round trip, from its first ten.
    fn grow(&mut self, acknowledged: usize, sample: Option<u64>, now: u64) {
        self.grow_window(acknowledged, sample, now);
        self.send_wanted = self
            .send_wanted
            .max((2 * self.congestion_window).min(BUFFER_LIMIT));
    }

    fn grow_window(&mut self, acknowledged: usize, sample: Option<u64>, now: u64) {
        let segment_size = self.segment_size;
        if self.congestion_window < self.threshold {
            // HyStart ends slow start as the window reaches the path's bandwidth-delay product: congestion avoidance takes over from the window it reached.
            if self.hystart.acknowledged(
                self.unacknowledged,
                self.high,
                sample,
                self.least_round_trip,
                self.congestion_window >= hystart::LEAST_WINDOW * segment_size,
                now,
            ) {
                self.threshold = self.congestion_window;
            } else if self.congestion_limited {
                let growth = match self.timed_out_to {
                    Some(_) => acknowledged.min(segment_size),
                    None => acknowledged,
                };
                self.congestion_window = (self.congestion_window + growth).min(self.threshold);
            }
            return;
        }
        match self.algorithm {
            // A segment a window's worth of bytes acknowledged, however many acknowledgments they come in (RFC 3465, section 2.1).
            Algorithm::Reno => {
                if self.congestion_limited {
                    self.avoided += acknowledged;
                    while self.avoided >= self.congestion_window {
                        self.avoided -= self.congestion_window;
                        self.congestion_window += segment_size;
                    }
                }
            }
            Algorithm::Cubic => {
                self.congestion_window = self.cubic.grow(
                    self.congestion_window,
                    acknowledged,
                    segment_size,
                    self.smoothed.unwrap_or(0),
                    now,
                    self.congestion_limited,
                );
            }
        }
    }

    /// A loss, with `flight` bytes in flight: returns the slow start threshold, to half of what was in flight for Reno, to 70% for CUBIC, which remembers the window too.
    fn reduce(&mut self, flight: usize) -> usize {
        self.hystart.reset();
        self.avoided = 0;
        match self.algorithm {
            Algorithm::Reno => (flight / 2).max(2 * self.segment_size),
            Algorithm::Cubic => {
                self.cubic
                    .reduce(self.congestion_window, flight, self.segment_size)
            }
        }
    }

    /// Update the round-trip estimates with a sample (RFC 6298, section 2).
    fn measure(&mut self, round_trip: u64) {
        self.least_round_trip = Some(
            self.least_round_trip
                .map_or(round_trip, |least| least.min(round_trip)),
        );
        match self.smoothed {
            None => {
                self.smoothed = Some(round_trip);
                self.variation = round_trip / 2;
            }
            Some(smoothed) => {
                self.variation = (3 * self.variation + smoothed.abs_diff(round_trip)) / 4;
                self.smoothed = Some((7 * smoothed + round_trip) / 8);
            }
        }
    }

    fn base_timeout(&self) -> u64 {
        match self.smoothed {
            Some(smoothed) => {
                (smoothed + (4 * self.variation).max(MINIMUM_VARIATION)).min(MAXIMUM_TIMEOUT)
            }
            None => INITIAL_TIMEOUT,
        }
    }

    /// Handle an acceptable segment's acknowledgment and window. Returns whether to go on to its payload.
    fn receive_acknowledgment(&mut self, segment: &Header, payload: &[u8], now: u64) -> bool {
        let acknowledgment = segment.acknowledgment;
        // SECURITY: These checks order the peer's acknowledgment, which may be any number, against `high` and `unacknowledged`, though the order compares numbers only within half the sequence space. They are exact: together they take an acknowledgment exactly when it is from `largest_window` before `unacknowledged` up to `high`, as what is in flight, at most `BUFFER_LIMIT` and a FIN, and the largest window, at most `u16::MAX << 14`, are together less than half the space. So are the handshake's checks of its acknowledgment, in `receive` and `receive_in_syn_sent`, against a flight of one sequence number, the SYN; and, once an acknowledgment is taken, its comparisons with `recovery`, `recover`, `timed_out_to`, the sample's end and `short_end`, which are within what was sent, as each is forgotten once acknowledged; and HyStart's with the end of its round, which is left behind only in congestion avoidance, as every return to slow start goes through `reduce`, which resets HyStart. The window's update compares the segment's numbers with those of the segment that last updated it, which decides only whether the peer's own window is taken; `receive_payload` orders only a segment that `acceptable` found in the window, by `within`; and the update of TS.Recent orders such a segment's number against `last_acknowledgment`, which is within half the space of `receive_next` while acknowledgments are sent (#120). A SACK block's two edges are not ordered, but checked as distances (`take_sack`); and `accepts_new_syn` has its own comment.
        if acknowledgment > self.high {
            // It acknowledges something not yet sent.
            self.acknowledge_invalid(now);
            return false;
        }
        // An acknowledgment older than the largest window the peer has offered is implausible (RFC 5961, section 5).
        if acknowledgment < self.unacknowledged
            && (self.unacknowledged - acknowledgment) as usize > self.largest_window
        {
            self.acknowledge_invalid(now);
            return false;
        }
        // The peer is alive: keep-alive counts its idle time from here.
        self.idle_since = now;
        self.keepalive_probes = 0;
        let window = usize::from(segment.window) << self.send_shift;
        let segment_size = self.segment_size;
        let advanced = acknowledgment > self.unacknowledged;
        let mut acknowledged = 0;
        // A round trip for each acknowledgment of new data, from its echo, for HyStart, to the millisecond.
        let mut sample = None;
        if advanced {
            let echo = segment
                .options
                .timestamp
                .filter(|_| self.timestamps)
                .map(|timestamp| timestamp.echo);
            if let Some(echo) = echo.filter(|&echo| echo != 0) {
                let ticks = self.timestamp(now).wrapping_sub(echo);
                sample = Some(u64::from(ticks) * TIMESTAMP_TICK)
                    .filter(|&round_trip| (ticks as i32) >= 0 && round_trip <= MAXIMUM_TIMEOUT);
            }
            acknowledged = self.acknowledge(acknowledgment, echo, now);
        }
        // The SACK blocks, beyond the cumulative acknowledgment as it now stands.
        let sacked = if self.sack {
            self.take_sack(&segment.options.sack)
        } else {
            0
        };
        if advanced {
            match self.recovery {
                // A full acknowledgment ends fast recovery (RFC 6582, section 3.2).
                Some(recovery) if acknowledgment >= recovery => {
                    self.congestion_window = self.threshold;
                    self.recovery = None;
                }
                // A partial one, without SACK: the next hole is lost too.
                Some(_) if !self.sack => {
                    self.retransmit_first = true;
                    self.congestion_window =
                        self.congestion_window.saturating_sub(acknowledged) + segment_size;
                }
                // With SACK, the scoreboard says what is lost, and what is in flight.
                Some(_) => {}
                None => self.grow(acknowledged, sample, now),
            }
            // Once what was sent before the timeout is acknowledged, slow start grows as fast as acknowledgments let it again.
            self.timed_out_to = self.timed_out_to.filter(|&high| acknowledgment < high);
            self.duplicates = 0;
        }
        // A duplicate acknowledgment (RFC 5681, section 2), or with SACK any that reports more data held beyond a gap (RFC 6675, section 2); with SACK, one that reports nothing new, such as a duplicate's report (RFC 2883), is none, but one that reports nothing at all still is, for a peer that takes SACK and sends no blocks.
        let duplicate = sacked > 0
            || (!advanced
                && acknowledgment == self.unacknowledged
                && payload.is_empty()
                && !segment.flags.contains(Flags::FIN)
                && window == self.window
                && self.high != self.unacknowledged
                && (!self.sack || segment.options.sack.is_empty()));
        if duplicate {
            // The third, or with SACK enough data held beyond the first unacknowledged byte, means it is lost, unless that is from before the last recovery or timeout (RFC 6582, section 3.2; RFC 6675, section 5); during recovery without SACK, each one means a segment has left the network.
            // Saturating: only new data acknowledged or a timeout resets the count, and a peer that keeps the timeout from coming (#122) can send duplicates for as long as it likes.
            self.duplicates = self.duplicates.saturating_add(1);
            if self.recovery.is_some() {
                if !self.sack {
                    self.congestion_window += segment_size;
                }
            } else if (self.duplicates as usize >= DUPLICATE_THRESHOLD
                || self.lost(self.sacked.len(), self.sacked_bytes()))
                && self.recover.is_none_or(|recover| acknowledgment > recover)
            {
                let flight = (self.high - self.unacknowledged) as usize;
                self.threshold = self.reduce(flight);
                // Without SACK, the window is inflated by the segments the duplicates say have left the network; with it, the pipe counts them.
                self.congestion_window = if self.sack {
                    self.threshold
                } else {
                    self.threshold + 3 * segment_size
                };
                self.recovery = Some(self.high);
                self.recover = Some(self.high);
                self.retransmit_first = true;
                self.retransmitted_to = self.unacknowledged;
                self.sample = None;
                self.statistics.fast_recoveries += 1;
            }
        }
        if self.window_sequence < segment.sequence
            || (self.window_sequence == segment.sequence
                && self.window_acknowledgment <= acknowledgment)
        {
            if window > 0 {
                self.probes = 0;
                // A closed window opens: the probes' backoff ends, and data in flight is timed afresh, as Linux does; and the time it was closed, which the peer limited, does not count in CUBIC's epoch.
                if self.window == 0 {
                    self.cubic.resume(now);
                    self.timeout = self.base_timeout();
                    self.retransmit_deadline =
                        (self.high != self.unacknowledged).then(|| now + self.timeout);
                }
            }
            self.window = window;
            self.largest_window = self.largest_window.max(window);
            self.window_sequence = segment.sequence;
            self.window_acknowledgment = acknowledgment;
        }
        if self.window == 0 && !self.orphaned {
            // The peer answers while its window is closed: it is alive, however long it stays closed, as long as a socket waits on the connection.
            self.retransmissions = 0;
        }
        if self.fin_sent && self.unacknowledged == self.high {
            match self.state {
                State::FinWait1 => {
                    self.state = State::FinWait2;
                    if self.orphaned {
                        self.close_deadline = Some(now + FIN_TIMEOUT);
                    }
                }
                State::Closing => self.enter_time_wait(now),
                State::LastAck => self.close_now(),
                _ => {}
            }
        }
        true
    }

    fn receive_payload(&mut self, segment: &Header, payload: &[u8], now: u64) {
        let receiving = matches!(
            self.state,
            State::Established | State::FinWait1 | State::FinWait2
        );
        if receiving && !payload.is_empty() {
            let mut sequence = segment.sequence;
            let mut data = payload;
            // SECURITY: Exact, though it orders the peer's number, which `acceptable` found in the window (`receive_acknowledgment`).
            if sequence < self.receive_next {
                let skip = (self.receive_next - sequence) as usize;
                data = &data[skip.min(data.len())..];
                sequence = self.receive_next;
            }
            let room = self
                .offered()
                .saturating_sub((sequence - self.receive_next) as usize);
            data = &data[..data.len().min(room)];
            // Nothing follows the FIN.
            if let Some(fin) = self.fin_at {
                let before_fin = if fin > sequence {
                    (fin - sequence) as usize
                } else {
                    0
                };
                data = &data[..data.len().min(before_fin)];
            }
            if !data.is_empty() && self.orphaned {
                // Nobody will read it: tell the peer, as Linux does, rather than let it believe its data arrived.
                self.abort();
                return;
            }
            if data.is_empty() {
                // Nothing new: a retransmission, to acknowledge again.
                self.ack_pending = true;
            } else if sequence == self.receive_next {
                let from = self.receive_next;
                self.receive_buffer.extend(data);
                self.receive_next = self.receive_next + data.len() as u32;
                let filled = self.reassemble();
                // What arrived, and what it let reassembly take from beyond the gap it filled.
                self.unacknowledged_received += (self.receive_next - from) as usize;
                self.measure_receive(segment, data.len(), now);
                self.adjust_receive_space(now);
                self.data_received_at = Some(now);
                // An interactive connection's answers carry its acknowledgments, as Linux's ping-pong mode leaves quick acknowledgments.
                let quick = self.quick_acks > 0 && !self.interactive;
                if quick {
                    self.quick_acks -= 1;
                }
                // Data that fills a gap, or part of one, is acknowledged at once (RFC 5681, section 4.2).
                if filled
                    || quick
                    || !self.out_of_order.is_empty()
                    || self.unacknowledged_received >= 2 * self.segment_size
                {
                    self.ack_pending = true;
                } else if self.ack_deadline.is_none() {
                    self.ack_deadline = Some(now + ACK_DELAY);
                }
            } else {
                self.hold(sequence, data);
                // A duplicate acknowledgment tells the sender of the gap.
                self.ack_pending = true;
            }
        }
        if segment.flags.contains(Flags::FIN) {
            self.ack_pending = true;
            if receiving && self.fin_at.is_none() {
                self.fin_at = Some(segment.sequence + payload.len() as u32);
            }
            if self.state == State::TimeWait {
                self.close_deadline = Some(now + TIME_WAIT);
            }
        }
        // SECURITY: Data held beyond a FIN that arrives after it is reassembled past the FIN, which is then never taken (#123). This is not a weakness: only a peer that sends data beyond its own FIN brings it about, and only its own stream, which it could as well have sent so, is affected; nothing grows or panics.
        if !self.fin_received && self.fin_at == Some(self.receive_next) {
            self.receive_next = self.receive_next + 1;
            self.fin_received = true;
            self.ack_pending = true;
            match self.state {
                State::Established => self.state = State::CloseWait,
                State::FinWait1 => self.state = State::Closing,
                _ => self.enter_time_wait(now),
            }
        }
    }

    /// Keep data that arrived beyond a gap, as disjoint ranges in order, merging it with those it touches or overlaps: so that the window of segments that follows a loss is one range, rather than one entry each, and what is held, being within the receive window and disjoint, never exceeds it. A merge keeps the largest range and copies into it only what lies outside it, at either end, so that small segments cost their own bytes however large the ranges they join. At most `OUT_OF_ORDER_LIMIT` ranges, and so holes, are kept; data that would make another is dropped.
    fn hold(&mut self, sequence: Sequence, data: &[u8]) {
        self.holds += 1;
        let held = self.holds;
        let offset = |at: Sequence| (at - self.receive_next) as usize;
        let (start, end) = (offset(sequence), offset(sequence) + data.len());
        // The ranges from `first` to `last`, exclusive, touch or overlap the data.
        let first = self
            .out_of_order
            .partition_point(|(at, bytes, _)| offset(*at) + bytes.len() < start);
        let last = self
            .out_of_order
            .partition_point(|(at, _, _)| offset(*at) <= end);
        if first == last {
            if self.out_of_order.len() < OUT_OF_ORDER_LIMIT {
                self.out_of_order
                    .insert(first, (sequence, data.iter().copied().collect(), held));
            }
            return;
        }
        let pieces: Vec<(usize, VecDeque<u8>)> = self
            .out_of_order
            .drain(first..last)
            .map(|(at, bytes, _)| (offset(at), bytes))
            .collect();
        let largest = (0..pieces.len())
            .max_by_key(|&index| pieces[index].1.len())
            .expect("a range touches the data");
        let mut pieces = pieces;
        let (base_start, mut base) = pieces.swap_remove(largest);
        let base_end = base_start + base.len();
        let merged_start = start.min(
            pieces
                .iter()
                .map(|&(at, _)| at)
                .fold(base_start, usize::min),
        );
        let merged_end = end.max(
            pieces
                .iter()
                .map(|(at, bytes)| at + bytes.len())
                .fold(base_end, usize::max),
        );
        // The bytes outside the base, from the data and the other ranges, which hold the same bytes where they overlap.
        let outside = |from: usize, to: usize| {
            let mut bytes = alloc::vec![0; to - from];
            let mut place = |at: usize, source: &mut dyn Iterator<Item = u8>, length: usize| {
                let (low, high) = (at.max(from), (at + length).min(to));
                for (index, byte) in source
                    .skip(low.saturating_sub(at))
                    .take(high.saturating_sub(low))
                    .enumerate()
                {
                    bytes[low - from + index] = byte;
                }
            };
            place(start, &mut data.iter().copied(), data.len());
            for (at, range) in &pieces {
                place(*at, &mut range.iter().copied(), range.len());
            }
            bytes
        };
        let front = outside(merged_start, base_start);
        let back = outside(base_end, merged_end);
        base.extend(back);
        base.extend(front.iter().copied());
        base.rotate_right(front.len());
        self.out_of_order
            .insert(first, (self.receive_next + merged_start as u32, base, held));
    }

    /// The SACK blocks for an acknowledgment, while data is held beyond a gap: the range that grew last first, then the others by how recently they grew, so that blocks repeat across acknowledgments, in case some are lost; as many as fit beside a timestamp (RFC 2018, section 4).
    fn sack_blocks(&self) -> SackBlocks {
        let mut blocks = SackBlocks::default();
        if !self.sack {
            return blocks;
        }
        let limit = SACK_BLOCKS - usize::from(self.timestamps);
        let mut before = u64::MAX;
        while blocks.len() < limit
            && let Some((start, bytes, held)) = self
                .out_of_order
                .iter()
                .filter(|(_, _, held)| *held < before)
                .max_by_key(|(_, _, held)| *held)
        {
            blocks.push(*start, *start + bytes.len() as u32);
            before = *held;
        }
        blocks
    }

    /// Take an acknowledgment's SACK blocks into the scoreboard: those beyond `unacknowledged` and within what was sent; others, from a duplicate's report (RFC 2883), a reordered acknowledgment, or a confused or hostile peer, are ignored. Returns how many sequence numbers they newly acknowledged.
    fn take_sack(&mut self, blocks: &SackBlocks) -> usize {
        let mut newly = 0;
        let sent = self.high - self.unacknowledged;
        for (start, end) in blocks.iter() {
            // As distances from `unacknowledged`, not by the order of sequence numbers, which compares two only within half the sequence space: a block whose edges are each within half of it from `unacknowledged`, `high` and each other may still span more than half, as `unacknowledged < start && start < end && end <= high` let through, and the scoreboard, out of order, would have `mark_sacked` slice backwards, and panic.
            let (from, to) = (start - self.unacknowledged, end - self.unacknowledged);
            if 0 < from && from < to && to <= sent {
                newly += self.mark_sacked(start, end);
            }
        }
        newly
    }

    /// Add a range to the scoreboard, merging those it touches or overlaps, unless it would make one more range than `SCOREBOARD_LIMIT`. Returns how many of its sequence numbers were new to it.
    fn mark_sacked(&mut self, start: Sequence, end: Sequence) -> usize {
        let first = self.sacked.partition_point(|&(_, last)| last < start);
        let last = self.sacked.partition_point(|&(first, _)| first <= end);
        if first == last {
            if self.sacked.len() >= SCOREBOARD_LIMIT {
                return 0;
            }
            self.sacked.insert(first, (start, end));
            return (end - start) as usize;
        }
        let known: usize = self.sacked[first..last]
            .iter()
            .map(|&(from, to)| (to.min(end) - from.max(start)) as usize)
            .sum();
        let merged = (
            self.sacked[first].0.min(start),
            self.sacked[last - 1].1.max(end),
        );
        self.sacked.splice(first..last, [merged]);
        (end - start) as usize - known
    }

    fn sacked_bytes(&self) -> usize {
        self.sacked
            .iter()
            .map(|&(start, end)| (end - start) as usize)
            .sum()
    }

    /// IsLost (RFC 6675, section 4) for a hole beneath `ranges` SACKed ranges of `bytes` in all: lost if they are `DUPLICATE_THRESHOLD` or more, or more than one fewer segments' worth.
    fn lost(&self, ranges: usize, bytes: usize) -> bool {
        ranges >= DUPLICATE_THRESHOLD || bytes > (DUPLICATE_THRESHOLD - 1) * self.segment_size
    }

    /// The holes in the scoreboard, from `unacknowledged` up to `high`, each with whether it is lost: the last, beyond every range, never is.
    fn holes(&self) -> impl Iterator<Item = (Sequence, Sequence, bool)> + '_ {
        let mut ranges = self.sacked.len();
        let mut bytes = self.sacked_bytes();
        let mut from = self.unacknowledged;
        self.sacked
            .iter()
            .copied()
            .chain([(self.high, self.high)])
            .map(move |(start, end)| {
                let hole = (from, start, self.lost(ranges, bytes));
                ranges = ranges.saturating_sub(1);
                bytes -= (end - start) as usize;
                from = end;
                hole
            })
    }

    /// The pipe (RFC 6675, section 4): an estimate of the sequence numbers in flight, which are those not SACKed and not lost, and those retransmitted.
    fn pipe(&self) -> usize {
        self.holes()
            .map(|(from, to, lost)| {
                let in_flight = if lost { 0 } else { (to - from) as usize };
                let retransmitted = if self.retransmitted_to > from {
                    (self.retransmitted_to.min(to) - from) as usize
                } else {
                    0
                };
                in_flight + retransmitted
            })
            .sum()
    }

    /// The next segment of a hole to retransmit in recovery (RFC 6675's NextSeg, rules 1 and 3): the first not yet retransmitted, of a lost hole if `lost`, of any below the highest SACKed range otherwise. Returns where it starts, and its length.
    fn next_hole(&self, lost: bool) -> Option<(Sequence, usize)> {
        let count = self.sacked.len();
        self.holes()
            .take(count)
            .take_while(|&(_, _, hole_lost)| hole_lost || !lost)
            .find_map(|(from, to, _)| {
                let start = from.max(self.retransmitted_to);
                (start < to).then(|| (start, ((to - start) as usize).min(self.segment_size)))
            })
    }

    /// Move held segments that the gap's filling has reached into the receive buffer. Returns whether any were.
    fn reassemble(&mut self) -> bool {
        let mut filled = false;
        while let Some((sequence, _, _)) = self.out_of_order.first()
            && *sequence <= self.receive_next
        {
            let (sequence, data, _) = self.out_of_order.remove(0);
            let skip = (self.receive_next - sequence) as usize;
            if skip < data.len() {
                self.receive_buffer.extend(data.range(skip..));
                self.receive_next = self.receive_next + (data.len() - skip) as u32;
            }
            filled = true;
        }
        filled
    }

    fn reset_by_peer(&mut self) {
        // A peer that had finished sending may reset once it has what it wanted; until then, a reset is an error, and ends a half-open connection that a listener would otherwise hand on.
        if !matches!(
            self.state,
            State::Closing | State::LastAck | State::TimeWait
        ) {
            self.error = Some(Error::ConnectionReset);
        }
        self.close_now();
    }

    // Sending segments.

    fn header(&self, sequence: Sequence, flags: Flags, now: u64) -> Header {
        let syn = flags.contains(Flags::SYN);
        let shift = if syn { 0 } else { self.receive_shift };
        let window = self.window_field(shift);
        let offering = syn && self.state == State::SynSent && self.offer_timestamps;
        let timestamp = (self.timestamps || offering).then(|| Timestamp {
            value: self.timestamp(now),
            echo: if self.timestamps { self.recent } else { 0 },
        });
        let options = if syn {
            Options {
                maximum_segment_size: Some(self.segment_limit.min(usize::from(u16::MAX)) as u16),
                window_scale: (self.state == State::SynSent || self.scaling)
                    .then_some(self.receive_shift),
                timestamp,
                sack_permitted: if self.state == State::SynSent {
                    self.offer_sack
                } else {
                    self.sack
                },
                ..Options::default()
            }
        } else {
            Options {
                timestamp,
                ..Options::default()
            }
        };
        Header {
            source_port: self.local.port(),
            destination_port: self.remote.port(),
            sequence,
            acknowledgment: if flags.contains(Flags::ACK) {
                self.receive_next
            } else {
                Sequence(0)
            },
            flags,
            window: window as u16,
            options,
        }
    }

    /// Whether TS.Recent may still be compared with: recorded less than 24 days ago (RFC 7323, section 5.5).
    fn recent_valid(&self, now: u64) -> bool {
        now.saturating_sub(self.recent_at) < TIMESTAMP_LIFETIME
    }

    /// This side's timestamp clock at `now`.
    fn timestamp(&self, now: u64) -> u32 {
        ((now / TIMESTAMP_TICK) as u32).wrapping_add(self.timestamp_offset)
    }

    /// A segment carrying an acknowledgment was sent.
    fn acknowledged(&mut self) {
        // The window as the segment just sent offered it, from where it acknowledged.
        self.advertised = self.window_field(self.receive_shift) << self.receive_shift;
        self.last_acknowledgment = self.receive_next;
        self.ack_pending = false;
        self.ack_deadline = None;
        self.awaiting_answer = false;
        self.unacknowledged_received = 0;
    }

    /// A segment carrying data was sent, acknowledging what has arrived: but no SACK blocks, which would take its payload's room, so that while data is held beyond a gap, a pending acknowledgment still follows to carry them.
    fn acknowledged_with_data(&mut self) {
        let blocks = self.ack_pending && self.sack && !self.out_of_order.is_empty();
        self.acknowledged();
        self.ack_pending = blocks;
    }

    /// Retransmit `length` bytes from `start`, a hole in the scoreboard, in recovery, or as much of them as the send queue gives in one segment's fragments. Returns how many `emit` took, or `None` if it had no room.
    fn retransmit_hole(
        &mut self,
        start: Sequence,
        length: usize,
        now: u64,
        emit: &mut impl FnMut(&Header, &[Fragment<'_>]) -> bool,
    ) -> Option<usize> {
        let header = self.header(start, Flags::ACK, now);
        let offset = (start - self.unacknowledged) as usize;
        let payload = self.send_buffer.payload(offset, length);
        let length = payload.len();
        if !emit(&header, payload.fragments()) {
            return None;
        }
        self.count_sent(start, length);
        self.retransmitted_to = start + length as u32;
        self.acknowledged_with_data();
        Some(length)
    }

    /// Emit the segments the connection has to send now, through `emit`, which returns `false` when it has no room for one; the rest wait for the next call.
    pub fn transmit(&mut self, now: u64, emit: &mut impl FnMut(&Header, &[Fragment<'_>]) -> bool) {
        if self.awaiting_answer {
            self.ack_deadline = crate::earlier(self.ack_deadline, Some(now + ANSWER_DELAY));
        }
        if let Some(sequence) = self.reset {
            let header = Header {
                sequence,
                acknowledgment: Sequence(0),
                flags: Flags::RST,
                window: 0,
                ..self.header(sequence, Flags::RST, now)
            };
            if emit(&header, &[]) {
                self.reset = None;
            }
        }
        match self.state {
            State::Closed => return,
            State::SynSent | State::SynReceived => {
                if self.next == self.initial_send {
                    let flags = if self.state == State::SynSent {
                        Flags::SYN
                    } else {
                        Flags::SYN | Flags::ACK
                    };
                    let header = self.header(self.initial_send, flags, now);
                    if emit(&header, &[]) {
                        self.next = self.initial_send + 1;
                        if self.high == self.initial_send {
                            self.sample = Some((self.next, now));
                        }
                        self.high = self.next;
                        self.retransmit_deadline.get_or_insert(now + self.timeout);
                        if flags.contains(Flags::ACK) {
                            self.acknowledged();
                        }
                    }
                } else if self.state == State::SynReceived && self.ack_pending {
                    // After a simultaneous open, the peer's SYN-ACK is acknowledged as in any synchronized state.
                    let header = self.header(self.next, Flags::ACK, now);
                    if emit(&header, &[]) {
                        self.acknowledged();
                    }
                }
                return;
            }
            _ => {}
        }
        let sending = matches!(
            self.state,
            State::Established
                | State::CloseWait
                | State::FinWait1
                | State::Closing
                | State::LastAck
        );
        // A keep-alive probe, as Linux sends it: a segment one before SND.UNA, carrying nothing, which the peer answers with an acknowledgment; unless, since it came due, the connection stopped being idle, or keep-alive was turned off.
        self.keepalive_due &= self.keepalive_deadline().is_some();
        if self.keepalive_due {
            let header = self.header(self.unacknowledged + u32::MAX, Flags::ACK, now);
            if emit(&header, &[]) {
                self.keepalive_due = false;
            }
        }
        if sending && self.probe {
            self.probe = false;
            // A window probe takes no sequence space: a segment one before SND.UNA, which the peer answers with its window, as Linux sends.
            if self.window == 0 && self.next == self.unacknowledged && !self.send_buffer.is_empty()
            {
                let header = self.header(self.unacknowledged + u32::MAX, Flags::ACK, now);
                if emit(&header, &[]) {
                    self.probes += 1;
                } else {
                    self.probe = true;
                }
            }
        }
        if sending && self.retransmit_first {
            // Only what was sent: an acknowledgment of more could not be taken.
            let in_flight =
                ((self.high - self.unacknowledged) as usize).min(self.send_buffer.len());
            let unsacked = self.sacked.first().map_or(usize::MAX, |&(start, _)| {
                (start - self.unacknowledged) as usize
            });
            // As much as one segment's fragments hold.
            let length = self
                .send_buffer
                .fit(0, in_flight.min(self.segment_size).min(unsacked));
            let fin = self.fin_sent && length == self.send_buffer.len();
            let flags = if fin {
                Flags::ACK | Flags::FIN
            } else {
                Flags::ACK
            };
            let header = self.header(self.unacknowledged, flags, now);
            if emit(&header, self.send_buffer.payload(0, length).fragments()) {
                self.count_sent(self.unacknowledged, length);
                self.retransmit_first = false;
                self.retransmitted_to = self
                    .retransmitted_to
                    .max(self.unacknowledged + length as u32);
                self.acknowledged_with_data();
            }
        }
        // In recovery with SACK, what may be sent is the congestion window less the pipe, and lost holes go first (RFC 6675, section 5).
        let recovering = sending && self.sack && self.recovery.is_some();
        let mut pipe = if recovering { self.pipe() } else { 0 };
        if recovering {
            while self.congestion_window.saturating_sub(pipe) >= self.segment_size
                && let Some((start, length)) = self.next_hole(true)
                && let Some(sent) = self.retransmit_hole(start, length, now, emit)
            {
                pipe += sent;
            }
        }
        if sending {
            loop {
                // After a timeout, what the peer has since selectively acknowledged is not sent again.
                if let Some(&(_, end)) = self
                    .sacked
                    .iter()
                    .find(|&&(start, end)| start <= self.next && self.next < end)
                {
                    self.next = end;
                    continue;
                }
                let offset = (self.next - self.unacknowledged) as usize;
                let in_flight = offset;
                let available = self.send_buffer.len().saturating_sub(offset);
                let fin_due = self.fin_queued && offset <= self.send_buffer.len();
                let allowance = if recovering {
                    self.window
                        .saturating_sub(offset)
                        .min(self.congestion_window.saturating_sub(pipe))
                } else {
                    self.window
                        .min(self.congestion_window)
                        .saturating_sub(in_flight)
                };
                let burst = match self.burst_sizes {
                    Some((smallest, largest))
                        if !(smallest..=largest).contains(&self.segment_size) =>
                    {
                        0
                    }
                    _ => self.burst,
                };
                let mut length = available.min(allowance).min(self.segment_size.max(burst));
                // A burst carries whole segments, and a short one at its end only where that segment would go at once on its own: the last of the data, with no short segment unacknowledged unless Nagle's algorithm is off.
                let tail = length % self.segment_size;
                if length > self.segment_size
                    && tail > 0
                    && !(length == available && (self.nodelay || self.short_end.is_none()))
                {
                    length -= tail;
                }
                // Sending again after a timeout, stop short of what the peer holds: a segment so cut is sent however short.
                let mut cut = false;
                if let Some(&(start, _)) = self.sacked.iter().find(|&&(start, _)| start > self.next)
                    && ((start - self.next) as usize) < length
                {
                    length = (start - self.next) as usize;
                    cut = true;
                }
                // As much as one segment's fragments hold: a burst so cut in whole segments, a segment so cut sent however short.
                let fitted = self.send_buffer.fit(offset, length);
                if fitted < length {
                    length = if fitted > self.segment_size {
                        fitted - fitted % self.segment_size
                    } else {
                        fitted
                    };
                    cut = true;
                }
                let fin = fin_due && length == available;
                if length == 0 && !fin {
                    break;
                }
                let short = length < self.segment_size && !fin && !cut;
                // The sender's silly window avoidance (RFC 1122, section 4.2.3.4): while data is in flight, a short segment that the windows cut short waits, unless it is at least half the largest window the peer has offered.
                if short && length < available && in_flight > 0 && length < self.largest_window / 2
                {
                    break;
                }
                // Nagle's algorithm (RFC 896), in Minshall's variant, as on Linux: a short segment waits while an earlier short segment is unacknowledged.
                if short && !self.nodelay && self.short_end.is_some() {
                    break;
                }
                let mut flags = Flags::ACK;
                if length > 0 && length == available {
                    flags = flags | Flags::PSH;
                }
                if fin {
                    flags = flags | Flags::FIN;
                }
                // New data after nothing was in flight: the idle time does not count in CUBIC's epoch.
                if self.high == self.unacknowledged && self.next == self.high {
                    self.cubic.resume(now);
                }
                let header = self.header(self.next, flags, now);
                if !emit(
                    &header,
                    self.send_buffer.payload(offset, length).fragments(),
                ) {
                    break;
                }
                self.count_sent(self.next, length);
                self.acknowledged_with_data();
                // New data, not sent again, soon after data arrived: an answer, as Linux's `tcp_event_new_data_sent` counts one.
                if self.next == self.high
                    && self
                        .data_received_at
                        .is_some_and(|at| now.saturating_sub(at) < ACK_DELAY)
                {
                    self.interactive = true;
                }
                pipe += length;
                let end = self.next + (length + usize::from(fin)) as u32;
                // In recovery, which clears the sample, nothing is timed: the acknowledgment that covers new data waits for the holes below it, which are sent again (Karn's algorithm, RFC 6298, section 3).
                if self.sample.is_none() && self.next == self.high && self.recovery.is_none() {
                    self.sample = Some((end, now));
                }
                if !length.is_multiple_of(self.segment_size) {
                    self.short_end = Some(end);
                }
                self.next = end;
                self.high = self.high.max(end);
                self.fin_sent |= fin;
                self.retransmit_deadline.get_or_insert(now + self.timeout);
                if fin {
                    break;
                }
            }
        }
        // With no new data to send, holes not yet taken for lost, which keep the acknowledgments coming (RFC 6675's NextSeg, rule 3).
        if recovering {
            while self.congestion_window.saturating_sub(pipe) >= self.segment_size
                && let Some((start, length)) = self.next_hole(false)
                && let Some(sent) = self.retransmit_hole(start, length, now, emit)
            {
                pipe += sent;
            }
        }
        // The congestion window limits what is sent when less than a segment of it is left; in slow start, as on Linux, when at least half of it is in flight, so that a sender that fills it in bursts still doubles it each round trip.
        if sending {
            let flight = if recovering {
                pipe
            } else {
                (self.next - self.unacknowledged) as usize
            };
            self.congestion_limited = flight + self.segment_size > self.congestion_window
                || (self.congestion_window < self.threshold
                    && 2 * flight >= self.congestion_window);
        }
        if self.ack_pending {
            // An acknowledgment carries the highest sequence number sent, which the peer expects even while this side goes back to retransmit, within the window the peer offers, as Linux's `tcp_acceptable_seq`.
            let edge = self.unacknowledged + self.window.min(u32::MAX as usize >> 1) as u32;
            let mut header = self.header(self.high.min(edge), Flags::ACK, now);
            header.options.sack = self.sack_blocks();
            if emit(&header, &[]) {
                self.acknowledged();
            }
        }
        // Data waits for a closed window to open: probe it when the timer expires (RFC 9293, section 3.8.6.1).
        if sending
            && self.window == 0
            && self.next == self.unacknowledged
            && !self.send_buffer.is_empty()
        {
            self.retransmit_deadline.get_or_insert(now + self.timeout);
        }
    }

    // Timers.

    /// When `poll` next has work.
    pub fn next_deadline(&self) -> Option<u64> {
        crate::earlier(
            crate::earlier(self.ack_deadline, self.retransmit_deadline),
            crate::earlier(self.close_deadline, self.keepalive_deadline()),
        )
    }

    /// Count a segment of `length` bytes of data from `sequence`, sent again if it starts before the highest sequence number sent.
    fn count_sent(&mut self, sequence: Sequence, length: usize) {
        if length == 0 {
            return;
        }
        let statistics = &mut self.statistics;
        statistics.data_segments += 1;
        statistics.data_bytes += length as u64;
        if sequence < self.high {
            statistics.retransmitted_segments += 1;
            statistics.retransmitted_bytes += length.min((self.high - sequence) as usize) as u64;
        }
    }

    /// Run the timers due at `now`: delayed acknowledgments, retransmission and window probes, keep-alive, and the end of TIME-WAIT or of an abandoned FIN-WAIT-2.
    pub fn poll(&mut self, now: u64) {
        if self.ack_deadline.is_some_and(|deadline| now >= deadline) {
            self.ack_deadline = None;
            self.ack_pending = true;
            // No answer carried it: acknowledged at once again, as Linux's delayed acknowledgment timer leaves ping-pong mode, until an answer follows what arrives again.
            self.awaiting_answer = false;
            self.interactive = false;
        }
        if self.close_deadline.is_some_and(|deadline| now >= deadline) {
            self.close_now();
            return;
        }
        // Keep-alive: probe the idle peer, or, after `KEEPALIVE_PROBES` unanswered, give up on it, as on a retransmission timeout.
        if self
            .keepalive_deadline()
            .is_some_and(|deadline| now >= deadline)
        {
            if self.keepalive_probes >= KEEPALIVE_PROBES {
                self.error = Some(Error::TimedOut);
                self.abort();
                return;
            }
            self.keepalive_probes += 1;
            self.keepalive_due = true;
        }
        if !self
            .retransmit_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            return;
        }
        self.retransmit_deadline = None;
        self.timeout = (self.timeout * 2).min(MAXIMUM_TIMEOUT);
        self.sample = None;
        match self.state {
            State::SynSent | State::SynReceived => {
                self.retransmissions += 1;
                if self.retransmissions >= SYN_ATTEMPTS {
                    self.error = Some(Error::TimedOut);
                    self.close_now();
                    return;
                }
                self.next = self.initial_send;
            }
            // A closed window that a closed socket's peer keeps closed: give up, whether or not data was in flight when it closed.
            _ if self.orphaned && self.window == 0 && self.probes >= ORPHAN_PROBES => {
                self.error = Some(Error::TimedOut);
                self.abort();
            }
            _ if self.high != self.unacknowledged => {
                self.retransmissions += 1;
                self.statistics.timeouts += 1;
                if self.retransmissions > RETRANSMISSIONS {
                    self.error = Some(Error::TimedOut);
                    self.abort();
                    return;
                }
                // Go back to the first unacknowledged segment, and start again from one segment's window (RFC 5681, section 3.1).
                let flight = (self.high - self.unacknowledged) as usize;
                self.threshold = self.reduce(flight);
                self.cubic.timed_out();
                // The path may have changed: HyStart judges against the round trips measured from here, as Linux's `bictcp_reset`.
                self.least_round_trip = None;
                self.congestion_window = self.segment_size;
                self.recovery = None;
                self.recover = Some(self.high);
                self.timed_out_to = Some(self.high);
                self.duplicates = 0;
                // What the peer selectively acknowledged, it may have given up (RFC 2018, section 8): only what it reports from here is skipped.
                self.sacked.clear();
                self.retransmitted_to = self.unacknowledged;
                self.next = self.unacknowledged;
                self.short_end = None;
                // The window closed on data in flight: nothing may be sent again until it opens, so probe it instead. What was sent is not forgotten: the peer may yet acknowledge it (RFC 9293, section 3.8.6).
                self.probe = self.window == 0;
            }
            // The persist timer: probe the closed window, for as long as the peer answers, unless nobody waits on the connection any more.
            _ => self.probe = true,
        }
    }
}

#[cfg(test)]
mod tests;
