// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! One connection's state machine (RFC 9293, section 3.10), with copying send and receive buffers.
//!
//! A connection does no I/O: `receive` takes a segment addressed to it, `transmit` emits the segments it has to send, and `poll` runs its timers, which `next_deadline` reports. Retransmission follows RFC 6298, with Karn's algorithm for round-trip samples, and timestamps (RFC 7323), when both sides offer them, time retransmissions too and reject old duplicates (PAWS); congestion control is NewReno (RFC 5681, RFC 6582), with an initial window of ten segments (RFC 6928); acknowledgments are delayed for at most `ACK_DELAY`, and every second full segment is acknowledged at once (RFC 1122, section 4.2.3.2). Resets and SYNs in a synchronized state are checked as RFC 5961 describes.

use super::{Flags, Header, Options, Sequence, Timestamp};
use crate::Error;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::net::SocketAddrV4;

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

/// The send and receive buffers' capacities, in bytes.
pub const BUFFER: usize = 256 * 1024;
/// The segment size assumed of a peer that does not say (RFC 9293, section 3.7.1).
pub const DEFAULT_SEGMENT_SIZE: usize = 536;
/// The retransmission timeout before any round trip is measured (RFC 6298).
pub const INITIAL_TIMEOUT: u64 = 1_000_000_000;
/// The least retransmission timeout, as on Linux; RFC 6298's one second is conservative for a data center.
pub const MINIMUM_TIMEOUT: u64 = 200_000_000;
/// The greatest retransmission timeout, to which backing off doubles.
pub const MAXIMUM_TIMEOUT: u64 = 120_000_000_000;
/// How many times a SYN is sent before the connection gives up.
pub const SYN_ATTEMPTS: u32 = 6;
/// How many times unacknowledged data is retransmitted before the connection gives up.
pub const RETRANSMISSIONS: u32 = 15;
/// The longest an acknowledgment is delayed.
pub const ACK_DELAY: u64 = 40_000_000;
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
/// The initial congestion window, in segments (RFC 6928).
const INITIAL_SEGMENTS: usize = 10;
/// The most out-of-order segments held for reassembly.
const OUT_OF_ORDER_LIMIT: usize = 64;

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
    pub local: SocketAddrV4,
    pub remote: SocketAddrV4,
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
    /// The end of the last short segment sent, for Nagle's algorithm.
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
    send_buffer: VecDeque<u8>,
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
    receive_buffer: VecDeque<u8>,
    /// Segments beyond `receive_next`, ordered, waiting for the gap before them to fill.
    out_of_order: Vec<(Sequence, VecDeque<u8>)>,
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

    // Congestion control.
    congestion_window: usize,
    threshold: usize,
    duplicates: u32,
    /// The highest sequence number sent when fast recovery began.
    recovery: Option<Sequence>,
    /// The highest sequence number sent when recovery or a timeout last began, below which duplicate acknowledgments start no new recovery (RFC 6582, section 3.2); forgotten once acknowledged, so that it never falls half the sequence space behind.
    recover: Option<Sequence>,
    /// Retransmit the first unacknowledged segment at once.
    retransmit_first: bool,

    statistics: Statistics,

    // Closing.
    close_deadline: Option<u64>,
    orphaned: bool,
    nodelay: bool,
}

/// The two slices of `buffer` that hold `length` bytes from `start`.
fn pieces(buffer: &VecDeque<u8>, start: usize, length: usize) -> [&[u8]; 2] {
    let (first, second) = buffer.as_slices();
    if start >= first.len() {
        let start = start - first.len();
        [&second[start..start + length], &[]]
    } else {
        let end = (start + length).min(first.len());
        [&first[start..end], &second[..start + length - end]]
    }
}

impl Connection {
    fn new(
        local: SocketAddrV4,
        remote: SocketAddrV4,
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
            send_buffer: VecDeque::new(),
            fin_queued: false,
            fin_sent: false,
            receive_next: Sequence(0),
            receive_shift: shift_for(BUFFER),
            scaling: false,
            offer_timestamps: true,
            timestamps: false,
            timestamp_offset: 0,
            recent: 0,
            recent_at: 0,
            last_acknowledgment: Sequence(0),
            receive_buffer: VecDeque::new(),
            out_of_order: Vec::new(),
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
            sample: None,
            retransmissions: 0,
            probe: false,
            probes: 0,
            last_invalid_ack: None,
            quick_acks: QUICK_ACKS,
            congestion_window: INITIAL_SEGMENTS * segment_limit.min(DEFAULT_SEGMENT_SIZE),
            threshold: usize::MAX,
            duplicates: 0,
            recovery: None,
            recover: None,
            retransmit_first: false,
            statistics: Statistics::default(),
            close_deadline: None,
            orphaned: false,
            nodelay: false,
        }
    }

    /// Open a connection from `local` to `remote`, over a route that carries segments of at most `segment_limit` bytes: `transmit` sends the SYN.
    pub fn connect(
        local: SocketAddrV4,
        remote: SocketAddrV4,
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
        local: SocketAddrV4,
        remote: SocketAddrV4,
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
        BUFFER - self.receive_buffer.len()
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
        if self.read_shutdown {
            return Ok(0);
        }
        if self.receive_buffer.is_empty() {
            return match self.error {
                Some(error) => Err(error),
                None if self.fin_received || self.state == State::Closed => Ok(0),
                None => Err(Error::WouldBlock),
            };
        }
        let mut copied = 0;
        for buffer in buffers {
            let length = buffer.len().min(self.receive_buffer.len() - copied);
            let [first, second] = pieces(&self.receive_buffer, copied, length);
            buffer[..first.len()].copy_from_slice(first);
            buffer[first.len()..length].copy_from_slice(second);
            copied += length;
            if copied == self.receive_buffer.len() {
                break;
            }
        }
        if !peek {
            self.receive_buffer.drain(..copied);
            // Advertise the opened window once it has grown enough to be worth a segment (RFC 1122, section 4.2.3.3); and, as Linux does, acknowledge at once data whose acknowledgment was delayed once the reader has taken it all, since the sender may be waiting for it.
            let opened = self.receive_window() - self.advertised.min(self.receive_window())
                >= (BUFFER / 2).min(self.segment_size);
            let drained = self.receive_buffer.is_empty() && self.ack_deadline.is_some();
            if opened || drained {
                self.ack_pending = true;
            }
        }
        Ok(copied)
    }

    /// Whether a write would not wait: the send buffer has room, or writing would fail.
    pub fn writable(&self) -> bool {
        match self.state {
            _ if self.error.is_some() || self.fin_queued => true,
            State::SynSent | State::SynReceived => false,
            State::Established | State::CloseWait => self.send_buffer.len() < BUFFER,
            _ => true,
        }
    }

    /// Buffer what fits of the concatenation of `pieces` for sending, returning how much. `WouldBlock` while connecting or when the buffer is full.
    pub fn write<'a>(
        &mut self,
        pieces: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<usize, Error> {
        if let Some(error) = self.error {
            return Err(error);
        }
        match self.state {
            _ if self.fin_queued => return Err(Error::BrokenPipe),
            State::SynSent | State::SynReceived => return Err(Error::WouldBlock),
            State::Established | State::CloseWait => {}
            _ => return Err(Error::BrokenPipe),
        }
        let room = BUFFER - self.send_buffer.len();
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
        BUFFER - self.send_buffer.len()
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
        self.close_deadline = None;
        self.ack_pending = false;
        self.release_sending();
    }

    /// Free the memory that sending and reassembly hold, which a connection that is done with them needs no more.
    fn release_sending(&mut self) {
        self.send_buffer = VecDeque::new();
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

    /// Whether a SYN may reopen this connection's addresses: a SYN beyond its sequence numbers, while it waits out TIME-WAIT (RFC 6191).
    pub fn accepts_new_syn(&self, segment: &Header) -> bool {
        self.state == State::TimeWait
            && segment.flags.contains(Flags::SYN)
            && !segment.flags.contains(Flags::ACK)
            && segment.sequence > self.receive_next
    }

    // Receiving segments.

    /// Whether a segment of `length` from `sequence` overlaps the receive window (RFC 9293, section 3.10.7.4).
    fn acceptable(&self, sequence: Sequence, length: usize) -> bool {
        let window = self.receive_window();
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
        self.send_buffer.drain(..data);
        self.unacknowledged = acknowledgment;
        self.next = self.next.max(acknowledgment);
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

    /// Update the round-trip estimates with a sample (RFC 6298, section 2).
    fn measure(&mut self, round_trip: u64) {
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
                (smoothed + 4 * self.variation).clamp(MINIMUM_TIMEOUT, MAXIMUM_TIMEOUT)
            }
            None => INITIAL_TIMEOUT,
        }
    }

    /// Handle an acceptable segment's acknowledgment and window. Returns whether to go on to its payload.
    fn receive_acknowledgment(&mut self, segment: &Header, payload: &[u8], now: u64) -> bool {
        let acknowledgment = segment.acknowledgment;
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
        let window = usize::from(segment.window) << self.send_shift;
        let segment_size = self.segment_size;
        if acknowledgment > self.unacknowledged {
            let echo = segment
                .options
                .timestamp
                .filter(|_| self.timestamps)
                .map(|timestamp| timestamp.echo);
            let acknowledged = self.acknowledge(acknowledgment, echo, now);
            match self.recovery {
                // A full acknowledgment ends fast recovery (RFC 6582, section 3.2).
                Some(recovery) if acknowledgment >= recovery => {
                    self.congestion_window = self.threshold;
                    self.recovery = None;
                }
                // A partial one: the next hole is lost too.
                Some(_) => {
                    self.retransmit_first = true;
                    self.congestion_window =
                        self.congestion_window.saturating_sub(acknowledged) + segment_size;
                }
                None if self.congestion_window < self.threshold => {
                    self.congestion_window += acknowledged.min(segment_size)
                }
                None => {
                    self.congestion_window +=
                        (segment_size * segment_size / self.congestion_window).max(1)
                }
            }
            self.duplicates = 0;
        } else if acknowledgment == self.unacknowledged
            && payload.is_empty()
            && !segment.flags.contains(Flags::FIN)
            && window == self.window
            && self.high != self.unacknowledged
        {
            // A duplicate acknowledgment (RFC 5681, section 2): the third means a segment is lost, unless it is from before the last recovery or timeout (RFC 6582, section 3.2); during recovery, each one means a segment has left the network.
            self.duplicates += 1;
            if self.recovery.is_some() {
                self.congestion_window += segment_size;
            } else if self.duplicates == 3
                && self.recover.is_none_or(|recover| acknowledgment > recover)
            {
                let flight = (self.high - self.unacknowledged) as usize;
                self.threshold = (flight / 2).max(2 * segment_size);
                self.congestion_window = self.threshold + 3 * segment_size;
                self.recovery = Some(self.high);
                self.recover = Some(self.high);
                self.retransmit_first = true;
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
                // A closed window opens: the probes' backoff ends, and data in flight is timed afresh, as Linux does.
                if self.window == 0 {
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
            if sequence < self.receive_next {
                let skip = (self.receive_next - sequence) as usize;
                data = &data[skip.min(data.len())..];
                sequence = self.receive_next;
            }
            let room = self
                .receive_window()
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
                self.receive_buffer.extend(data);
                self.receive_next = self.receive_next + data.len() as u32;
                self.unacknowledged_received += data.len();
                let filled = self.reassemble();
                let quick = self.quick_acks > 0;
                if quick {
                    self.quick_acks -= 1;
                }
                if filled || quick || self.unacknowledged_received >= 2 * self.segment_size {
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
        let offset = |at: Sequence| (at - self.receive_next) as usize;
        let (start, end) = (offset(sequence), offset(sequence) + data.len());
        // The ranges from `first` to `last`, exclusive, touch or overlap the data.
        let first = self
            .out_of_order
            .partition_point(|(at, bytes)| offset(*at) + bytes.len() < start);
        let last = self
            .out_of_order
            .partition_point(|(at, _)| offset(*at) <= end);
        if first == last {
            if self.out_of_order.len() < OUT_OF_ORDER_LIMIT {
                self.out_of_order
                    .insert(first, (sequence, data.iter().copied().collect()));
            }
            return;
        }
        let pieces: Vec<(usize, VecDeque<u8>)> = self
            .out_of_order
            .drain(first..last)
            .map(|(at, bytes)| (offset(at), bytes))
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
            .insert(first, (self.receive_next + merged_start as u32, base));
    }

    /// Move held segments that the gap's filling has reached into the receive buffer. Returns whether any were.
    fn reassemble(&mut self) -> bool {
        let mut filled = false;
        while let Some((sequence, _)) = self.out_of_order.first()
            && *sequence <= self.receive_next
        {
            let (sequence, data) = self.out_of_order.remove(0);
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
        let window = (self.receive_window() >> shift).min(usize::from(u16::MAX));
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

    /// A segment carrying an acknowledgment was sent.
    /// Whether TS.Recent may still be compared with: recorded less than 24 days ago (RFC 7323, section 5.5).
    fn recent_valid(&self, now: u64) -> bool {
        now.saturating_sub(self.recent_at) < TIMESTAMP_LIFETIME
    }

    /// This side's timestamp clock at `now`.
    fn timestamp(&self, now: u64) -> u32 {
        ((now / TIMESTAMP_TICK) as u32).wrapping_add(self.timestamp_offset)
    }

    fn acknowledged(&mut self) {
        self.last_acknowledgment = self.receive_next;
        self.ack_pending = false;
        self.ack_deadline = None;
        self.unacknowledged_received = 0;
        self.advertised = self
            .receive_window()
            .min(usize::from(u16::MAX) << self.receive_shift);
    }

    /// Emit the segments the connection has to send now, through `emit`, which returns `false` when it has no room for one; the rest wait for the next call.
    pub fn transmit(&mut self, now: u64, emit: &mut impl FnMut(&Header, &[&[u8]]) -> bool) {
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
            let length = in_flight.min(self.segment_size);
            let fin = self.fin_sent && length == self.send_buffer.len();
            let flags = if fin {
                Flags::ACK | Flags::FIN
            } else {
                Flags::ACK
            };
            let header = self.header(self.unacknowledged, flags, now);
            if emit(&header, &pieces(&self.send_buffer, 0, length)) {
                self.count_sent(self.unacknowledged, length);
                self.retransmit_first = false;
                self.acknowledged();
            }
        }
        if sending {
            loop {
                let offset = (self.next - self.unacknowledged) as usize;
                let in_flight = offset;
                let available = self.send_buffer.len().saturating_sub(offset);
                let fin_due = self.fin_queued && offset <= self.send_buffer.len();
                let allowance = self
                    .window
                    .min(self.congestion_window)
                    .saturating_sub(in_flight);
                let mut length = available
                    .min(allowance)
                    .min(self.segment_size.max(self.burst));
                // A burst carries whole segments, and a short one at its end only where that segment would go at once on its own: the last of the data, with no short segment unacknowledged unless Nagle's algorithm is off.
                let tail = length % self.segment_size;
                if length > self.segment_size
                    && tail > 0
                    && !(length == available
                        && (self.nodelay
                            || self.short_end.is_none_or(|end| end <= self.unacknowledged)))
                {
                    length -= tail;
                }
                let fin = fin_due && length == available;
                if length == 0 && !fin {
                    break;
                }
                let short = length < self.segment_size && !fin;
                // The sender's silly window avoidance (RFC 1122, section 4.2.3.4): while data is in flight, a short segment that the windows cut short waits, unless it is at least half the largest window the peer has offered.
                if short && length < available && in_flight > 0 && length < self.largest_window / 2
                {
                    break;
                }
                // Nagle's algorithm (RFC 896), in Minshall's variant, as on Linux: a short segment waits while an earlier short segment is unacknowledged.
                if short
                    && !self.nodelay
                    && self.short_end.is_some_and(|end| end > self.unacknowledged)
                {
                    break;
                }
                let mut flags = Flags::ACK;
                if length > 0 && length == available {
                    flags = flags | Flags::PSH;
                }
                if fin {
                    flags = flags | Flags::FIN;
                }
                let header = self.header(self.next, flags, now);
                if !emit(&header, &pieces(&self.send_buffer, offset, length)) {
                    break;
                }
                self.count_sent(self.next, length);
                self.acknowledged();
                let end = self.next + (length + usize::from(fin)) as u32;
                if self.sample.is_none() && self.next == self.high {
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
        if self.ack_pending {
            // An acknowledgment carries the highest sequence number sent, which the peer expects even while this side goes back to retransmit, within the window the peer offers, as Linux's `tcp_acceptable_seq`.
            let edge = self.unacknowledged + self.window.min(u32::MAX as usize >> 1) as u32;
            let header = self.header(self.high.min(edge), Flags::ACK, now);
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
        [
            self.ack_deadline,
            self.retransmit_deadline,
            self.close_deadline,
        ]
        .into_iter()
        .flatten()
        .min()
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

    /// Run the timers due at `now`: delayed acknowledgments, retransmission and window probes, and the end of TIME-WAIT or of an abandoned FIN-WAIT-2.
    pub fn poll(&mut self, now: u64) {
        if self.ack_deadline.is_some_and(|deadline| now >= deadline) {
            self.ack_deadline = None;
            self.ack_pending = true;
        }
        if self.close_deadline.is_some_and(|deadline| now >= deadline) {
            self.close_now();
            return;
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
                self.threshold = (flight / 2).max(2 * self.segment_size);
                self.congestion_window = self.segment_size;
                self.recovery = None;
                self.recover = Some(self.high);
                self.duplicates = 0;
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
