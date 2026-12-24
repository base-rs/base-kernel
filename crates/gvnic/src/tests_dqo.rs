// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The driver against the model of the device, with DQO's queues: setting them up, sending and receiving round their rings, holding missed frames, its interrupts, and each way it can fail.

use crate::model::{Descriptor, INTERRUPT_DOORBELLS, Model, RECEIVE_DOORBELLS, TRANSMIT_DOORBELLS};
use crate::{Doorbells, Error, Format, Gvnic, admin, start};
use std::vec;
use std::vec::Vec;

/// In an interrupt doorbell: enabled; and enabled, its interval unchanged.
const ENABLE: u32 = 1;
const ENABLE_UNCHANGED: u32 = 1 | (3 << 3);

/// A transmit completion's kinds: a miss, a packet's, a re-injection, a descriptor's; and the bit that makes a packet's a miss.
const MISS: u16 = 1;
const PACKET: u16 = 2;
const REINJECTION: u16 = 3;
const DESCRIPTOR: u16 = 4;
const MISS_TAG: u16 = 1 << 15;

/// A device with DQO's queues, of 64 entries each.
fn descriptor() -> Descriptor {
    Descriptor {
        transmit_entries: 64,
        receive_entries: 64,
        options: vec![(0x4, vec![0; 8])],
        ..Descriptor::default()
    }
}

fn device() -> Model {
    Model::new(4, 4, descriptor().bytes())
}

/// The device set up, with 5 MSI-X entries, and so 2 queue pairs at most.
fn started(model: &Model, pairs: usize) -> Gvnic<Model> {
    start(model.clone(), 0, 5, pairs).expect("started")
}

fn frame(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| (index as u8).wrapping_add(seed))
        .collect()
}

#[test]
fn spaces_interrupts_as_asked() {
    let model = device();
    let intervals = crate::Intervals {
        receive: 7,
        transmit: crate::Intervals::MAXIMUM,
    };
    let gvnic = crate::start_with(model.clone(), 0, 5, 2, intervals).expect("started");
    let doorbell = |block| model.state().doorbells[&(INTERRUPT_DOORBELLS + block)];
    // The odd microsecond left out, in units of 2 µs; the most the field holds.
    let most = ENABLE | (0xFFF << 5);
    assert_eq!((doorbell(0), doorbell(1)), (most, most));
    assert_eq!(
        (doorbell(2), doorbell(3)),
        (ENABLE | (3 << 5), ENABLE | (3 << 5))
    );
    // And as before, once the device is set up again.
    let description = gvnic.description.clone();
    drop(gvnic);
    model.state().doorbells.clear();
    crate::restart(model.clone(), 0, 5, 2, intervals, &description).expect("restarted");
    assert_eq!((doorbell(0), doorbell(2)), (most, ENABLE | (3 << 5)));
}

#[test]
fn sets_up_dqo_queues_without_page_lists() {
    let model = device();
    let gvnic = started(&model, 2);
    assert_eq!(gvnic.description.format, Format::Dqo);
    assert_eq!(gvnic.pairs.len(), 2);
    assert_eq!(gvnic.pairs[1].entries(), [1, 3]);
    assert_eq!(
        gvnic.pairs[1].doorbells(),
        Doorbells {
            transmit: TRANSMIT_DOORBELLS + 1,
            counter: 0,
            receive: RECEIVE_DOORBELLS + 1,
            interrupts: [INTERRUPT_DOORBELLS + 1, INTERRUPT_DOORBELLS + 3],
        }
    );
    let state = model.state();
    use admin::*;
    assert_eq!(
        state.commands,
        [
            VERIFY_DRIVER_COMPATIBILITY,
            DESCRIBE_DEVICE,
            CONFIGURE_DEVICE_RESOURCES,
            CREATE_TRANSMIT_QUEUE,
            CREATE_TRANSMIT_QUEUE,
            CREATE_RECEIVE_QUEUE,
            CREATE_RECEIVE_QUEUE,
        ]
    );
    assert_eq!(state.resources.expect("resources").6, DQO_RDA);
    assert!(state.lists.is_empty());
    for queue in &state.transmit {
        assert_eq!((queue.size, queue.completions_size), (64, 64));
    }
    for queue in &state.receive {
        // Its buffer queue's tail as last rung: all but one of its buffers posted, the device told of them in batches of 32.
        assert_eq!((queue.size, queue.buffers, queue.filled), (64, 64, 32));
    }
    // The transmit queues' interrupts at least 50 µs apart, and the receive queues' 20 µs, in 2 µs units from bit 5.
    for block in 0..2 {
        assert_eq!(
            state.doorbells[&(INTERRUPT_DOORBELLS + block)],
            ENABLE | (25 << 5)
        );
    }
    for block in 2..4 {
        assert_eq!(
            state.doorbells[&(INTERRUPT_DOORBELLS + block)],
            ENABLE | (10 << 5)
        );
    }
}

#[test]
fn says_its_first_completions() {
    let model = device();
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    pair.transmitter().send(|_| Some(60));
    pair.flush();
    pair.reclaim();
    model
        .state()
        .deliver_dqo(0, &frame(64, 0), true, false, None);
    pair.receive(64, |_, _, _| {});
    let notes = model.state().notes.clone();
    assert_eq!(
        notes[1..],
        [
            "queue pair 0's first transmit completion of kind 2: 0x0",
            "queue pair 0's first receive completion: length 64, error false, end true, buffer 0, status 0x02, verified false",
        ]
    );
}

#[test]
fn refuses_transmit_queues_too_small_for_its_reports() {
    let small = Descriptor {
        transmit_entries: 32,
        ..descriptor()
    };
    assert_eq!(
        start(Model::new(4, 4, small.bytes()), 0, 5, 1).err(),
        Some(Error::Unusable(
            "the device's transmit queues are too small for DQO's reports of their progress"
        ))
    );
}

#[test]
fn refuses_receive_queues_too_small_for_its_batches() {
    let small = Descriptor {
        receive_entries: 32,
        ..descriptor()
    };
    assert_eq!(
        start(Model::new(4, 4, small.bytes()), 0, 5, 1).err(),
        Some(Error::Unusable(
            "the device's receive queues are too small for DQO's batches of buffers"
        ))
    );
}

#[test]
fn sends_frames_round_its_ring_as_the_device_reads_it() {
    let model = device();
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    // Two descriptors a frame: past the ring's 64 many times over, which only descriptor completions let it.
    for index in 0..100u8 {
        let sent = frame(60 + usize::from(index), index);
        let checksummed = index % 2 == 0;
        let write = |buffer: &mut [u8]| {
            assert_eq!(buffer.len(), 2048);
            buffer[..sent.len()].copy_from_slice(&sent);
            Some(sent.len())
        };
        let mut transmitter = pair.transmitter();
        assert!(transmitter.completes_checksums());
        assert!(if checksummed {
            transmitter.send_checksummed(34, 16, write)
        } else {
            transmitter.send(write)
        });
        pair.flush();
        let state = model.state();
        let last = state.sent.last().unwrap();
        assert_eq!(last.frame, sent);
        assert_eq!(last.flags & (1 << 6) != 0, checksummed);
        // Its buffer, and the ring as far as the device read it, if this frame asked it to say.
        let reported = usize::from(last.flags >> 7);
        drop(state);
        assert_eq!(pair.reclaim(), 1 + reported);
    }
    // A descriptor completion asked for at most every 32 descriptors.
    let reports = model
        .state()
        .sent
        .iter()
        .filter(|sent| sent.flags & (1 << 7) != 0)
        .count();
    assert_eq!(reports, 200 / 32);
    // A flush with nothing written rings nothing.
    model.state().doorbells.clear();
    pair.flush();
    assert!(model.state().doorbells.is_empty());
}

#[test]
fn holds_missed_frames_until_re_injected() {
    let model = device();
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    model.state().holding = true;
    // Until the ring or the pool of buffers is full.
    let mut sent = 0;
    while pair.transmitter().send(|_| Some(60)) {
        sent += 1;
        pair.flush();
    }
    assert!(sent >= 24, "{sent}");
    // The ring freed as far as the device has read it, though no buffer.
    assert!(pair.reclaim() >= 1);
    {
        let mut state = model.state();
        // Tag 0 missed, as a miss, and tag 1, as a packet's completion marked so; then 0 re-injected, 1 completed, and 2 named twice, one of each kind.
        state.complete_transmit(0, MISS, 0);
        state.complete_transmit(0, PACKET, 1 | MISS_TAG);
        state.complete_transmit(0, MISS, 99);
    }
    assert_eq!(pair.reclaim(), 0);
    {
        let mut state = model.state();
        state.complete_transmit(0, REINJECTION, 0);
        state.complete_transmit(0, PACKET, 1);
        state.complete_transmit(0, PACKET, 2);
        state.complete_transmit(0, REINJECTION, 2);
        // A tag beyond the pool, and a kind the driver lacks.
        state.complete_transmit(0, PACKET, 999);
        state.complete_transmit(0, 7, 0);
    }
    assert_eq!(pair.reclaim(), 3);
    {
        // As far as the device has read the ring; and so far again, which frees no more.
        let mut state = model.state();
        let read = state.transmit[0].sent as u16;
        state.complete_transmit(0, DESCRIPTOR, read);
        state.complete_transmit(0, DESCRIPTOR, read);
    }
    assert!(pair.reclaim() <= 1);
    // Seven more missed, ten in all: the first and the tenth said, and the first re-injection.
    for tag in 3..10 {
        model.state().complete_transmit(0, MISS, tag);
    }
    pair.reclaim();
    let said: Vec<_> = model
        .state()
        .notes
        .iter()
        .filter(|note| note.contains("'s device has"))
        .cloned()
        .collect();
    assert_eq!(
        said,
        [
            "queue pair 0's device has missed 1 frame, the last with tag 0x0",
            "queue pair 0's device has re-injected 1 frame, the last with tag 0x0",
            "queue pair 0's device has missed 10 frames, the last with tag 0x9",
        ]
    );
    // A frame not written takes nothing; one written too long is cut to its buffer.
    assert!(pair.transmitter().send(|_| None));
    assert!(pair.transmitter().send(|_| Some(3000)));
    pair.flush();
    assert_eq!(model.state().sent.last().unwrap().frame.len(), 2048);
}

#[test]
fn sends_no_more_than_its_pool_of_buffers() {
    // A ring of 256 entries, whose room outlasts its pool of buffers.
    let large = Descriptor {
        transmit_entries: 256,
        ..descriptor()
    };
    let model = Model::new(4, 4, large.bytes());
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    model.state().holding = true;
    let mut sent = 0;
    while pair.transmitter().send(|_| Some(60)) {
        sent += 1;
    }
    // Half of what the completion queue holds besides descriptor completions, less a quarter of it, for bursts.
    let tags = (256 - 256 / 32) / 2;
    assert_eq!(sent, tags - tags / 4);
}

#[test]
fn receives_frames_round_its_rings() {
    let model = device();
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    let mut received = Vec::new();
    assert_eq!(pair.receive(64, |_, _, _| unreachable!("no frame")), 0);
    // Past the buffer queue's 64 and the completion queue's, and its generation's flip, more than three times.
    for index in 0..200u8 {
        assert!(
            model
                .state()
                .deliver_dqo(0, &frame(64, index), true, false, None)
        );
        assert_eq!(
            pair.receive(64, |frame, _, _| received.push(frame.to_vec())),
            1
        );
    }
    assert_eq!(
        received,
        (0..200).map(|index| frame(64, index)).collect::<Vec<_>>()
    );
}

#[test]
fn receives_no_more_than_its_limit_or_the_buffers_the_device_sees() {
    let model = device();
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    // 32 seen of the 63 posted, the doorbell rung for each batch of 32.
    for index in 0..32 {
        assert!(
            model
                .state()
                .deliver_dqo(0, &frame(80, index), true, false, None)
        );
    }
    assert!(
        !model
            .state()
            .deliver_dqo(0, &frame(80, 32), true, false, None)
    );
    assert_eq!(pair.receive(3, |_, _, _| {}), 3);
    assert_eq!(pair.receive(64, |_, _, _| {}), 29);
    assert!(
        model
            .state()
            .deliver_dqo(0, &frame(80, 32), true, false, None)
    );
}

#[test]
fn drops_frames_with_errors_spanning_buffers_or_naming_none_posted() {
    let model = device();
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    {
        let mut state = model.state();
        state.deliver_dqo(0, &frame(64, 0), true, true, None);
        state.deliver_dqo(0, &frame(64, 1), false, false, None);
        state.deliver_dqo(0, &frame(64, 2), true, false, None);
        // Longer than its buffer, as its completion says.
        state.deliver_dqo(0, &frame(64, 3), true, false, Some(3000));
        state.complete_receive(0, 99, 64, true, false);
        state.deliver_dqo(0, &frame(64, 4), true, false, None);
    }
    let mut received = Vec::new();
    assert_eq!(
        pair.receive(64, |frame, _, _| received.push(frame.to_vec())),
        6
    );
    assert_eq!(received, [frame(64, 4)]);
    assert_eq!(
        (pair.statistics().received, pair.statistics().dropped),
        (1, 5)
    );
    // The first of each reason, said once: the second frame of the spanning one is not.
    let said: Vec<_> = model
        .state()
        .notes
        .iter()
        .filter_map(|note| {
            note.strip_prefix("queue pair 0's receive completion ")?
                .split_once(", and is dropped")
                .map(|(why, _)| std::string::String::from(why))
        })
        .collect();
    assert_eq!(
        said,
        [
            "says it has an error",
            "spans buffers",
            "is longer than its buffer",
            "names a buffer not posted"
        ]
    );
}

#[test]
fn answers_through_the_transmitter_it_is_given() {
    let model = device();
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    model
        .state()
        .deliver_dqo(0, &frame(70, 1), true, false, None);
    pair.receive(64, |frame, _, mut transmitter| {
        assert!(transmitter.send(|buffer| {
            buffer[..frame.len()].copy_from_slice(frame);
            Some(frame.len())
        }));
    });
    pair.flush();
    assert_eq!(model.state().sent[0].frame, frame(70, 1));
}

#[test]
fn enables_interrupts_unless_their_events_are_here() {
    let model = device();
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    model.state().holding = true;
    let last = |block: u32| model.state().doorbells[&(INTERRUPT_DOORBELLS + block)];
    assert!(pair.enable_receive_interrupts());
    assert_eq!(last(2), ENABLE_UNCHANGED);
    pair.disable_receive_interrupts();
    model
        .state()
        .deliver_dqo(0, &frame(64, 0), true, false, None);
    assert!(!pair.enable_receive_interrupts());
    assert!(pair.enable_transmit_interrupts());
    assert_eq!(last(0), ENABLE_UNCHANGED);
    pair.disable_transmit_interrupts();
    pair.transmitter().send(|_| Some(60));
    pair.flush();
    model.state().complete_transmit(0, PACKET, 0);
    assert!(!pair.enable_transmit_interrupts());
}

#[test]
fn enables_interrupts_after_each_poll_for_the_device_to_write_back() {
    let model = device();
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    model.state().holding = true;
    model.state().interrupts.clear();
    // How often each interrupt was enabled: the transmit queue's, and the receive queue's.
    let enabled = |block: u32| {
        model
            .state()
            .interrupts
            .iter()
            .filter(|&&entry| entry == (INTERRUPT_DOORBELLS + block, ENABLE_UNCHANGED))
            .count()
    };
    // Nothing to take: enabled once, not again while it is.
    assert_eq!(pair.receive(64, |_, _, _| unreachable!()), 0);
    assert_eq!(pair.receive(64, |_, _, _| unreachable!()), 0);
    assert_eq!(enabled(2), 1);
    // A frame taken, which may have fired it: enabled again.
    model
        .state()
        .deliver_dqo(0, &frame(64, 0), true, false, None);
    assert_eq!(pair.receive(64, |_, _, _| {}), 1);
    assert_eq!(enabled(2), 2);
    // As many as asked for, perhaps more to come: not enabled, so that the caller polls again; and then.
    for sequence in 0..2 {
        model
            .state()
            .deliver_dqo(0, &frame(64, sequence), true, false, None);
    }
    assert_eq!(pair.receive(1, |_, _, _| {}), 1);
    assert_eq!(enabled(2), 2);
    assert_eq!(pair.receive(64, |_, _, _| {}), 1);
    assert_eq!(enabled(2), 3);
    // Nothing in flight: the transmit queue's is not enabled; a frame told of, it is, once.
    assert_eq!(pair.reclaim(), 0);
    assert_eq!(enabled(0), 0);
    for _ in 0..2 {
        assert!(pair.transmitter().send(|_| Some(60)));
        pair.flush();
    }
    assert_eq!(enabled(0), 1);
    // Its completion taken, with the ring not yet said to be read: enabled again, for that.
    model.state().complete_transmit(0, PACKET, 0);
    model.state().complete_transmit(0, PACKET, 1);
    assert_eq!(pair.reclaim(), 2);
    assert_eq!(enabled(0), 2);
}

#[test]
fn says_once_that_its_transmit_queue_ran_out() {
    let model = device();
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    model.state().holding = true;
    while pair.transmitter().send(|_| Some(60)) {}
    assert!(!pair.transmitter().send(|_| Some(60)));
    pair.flush();
    pair.reclaim();
    pair.reclaim();
    let said: Vec<_> = model
        .state()
        .notes
        .iter()
        .filter(|note| note.contains("ran out"))
        .cloned()
        .collect();
    assert_eq!(
        said,
        ["queue pair 0's transmit queue ran out of room, of 31 buffers"]
    );
    // As many as the pool of small buffers holds, two refused, none completed.
    let statistics = pair.statistics();
    assert_eq!(
        (statistics.sent, statistics.refused, statistics.completed),
        (24, 2, 0)
    );
    model.state().complete_transmit(0, PACKET, 0);
    pair.reclaim();
    assert_eq!(pair.statistics().completed, 1);
}

#[test]
fn fails_wherever_memory_runs_out_or_a_command_fails() {
    let counting = device();
    counting.state().allocations = Some(usize::MAX);
    started(&counting, 2);
    let made = usize::MAX - counting.state().allocations.unwrap();
    for allowed in 0..made {
        let model = device();
        model.state().allocations = Some(allowed);
        assert_eq!(start(model.clone(), 0, 5, 2).err(), Some(Error::NoMemory));
    }
    for command in [admin::CREATE_TRANSMIT_QUEUE, admin::CREATE_RECEIVE_QUEUE] {
        let model = device();
        model.state().failures.insert(command, 0xFFFF_FFF7);
        assert_eq!(
            start(model, 0, 5, 1).err(),
            Some(Error::Failed {
                command,
                status: 0xFFFF_FFF7
            })
        );
    }
}

#[test]
fn refuses_doorbells_beyond_their_bar() {
    for wild in [
        TRANSMIT_DOORBELLS,
        RECEIVE_DOORBELLS,
        INTERRUPT_DOORBELLS,
        INTERRUPT_DOORBELLS + 2,
    ] {
        let model = device();
        model.state().wild_doorbell = Some(wild);
        assert_eq!(
            start(model, 0, 5, 1).err(),
            Some(Error::Doorbell {
                index: 0x400,
                limit: 0x400
            })
        );
    }
}

#[test]
fn trusts_checksums_the_device_checked_without_error() {
    // Processed, and processed with an error in its IP header, its TCP or UDP checksum, or an outer IP header; unprocessed; and IPv6 with extension headers.
    for (status, extensions, verified) in [
        (0x08, false, true),
        (0x08 | 0x10, false, false),
        (0x08 | 0x20, false, false),
        (0x08 | 0x40, false, false),
        (0x00, false, false),
        (0x08, true, false),
    ] {
        let model = device();
        let mut gvnic = started(&model, 1);
        let pair = &mut gvnic.pairs[0];
        {
            let mut state = model.state();
            state.receive_status = status;
            state.receive_extensions = extensions;
            state.deliver_dqo(0, &frame(64, 0), true, false, None);
        }
        let mut seen = Vec::new();
        pair.receive(64, |_, verified, _| seen.push(verified));
        assert_eq!(seen, [verified], "{status:#x} {extensions}");
    }
}

/// `sum` less `value`, in ones' complement, as the driver takes a burst's length out of its pseudo-header's sum.
fn less(sum: u16, value: u16) -> u16 {
    let total = u32::from(sum) + u32::from(!value);
    ((total & 0xFFFF) + (total >> 16)) as u16
}

#[test]
fn hands_the_device_bursts_to_cut() {
    let ring = Descriptor {
        transmit_entries: 256,
        ..descriptor()
    };
    let model = Model::new(4, 4, ring.bytes());
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    assert!(pair.segments());
    // 20,000 bytes: 54 of headers, the TCP segment from byte 34, its checksum 16 bytes into it, holding the sum of the burst's pseudo-header.
    let length = 20_000;
    let sum = 0x1234u16;
    assert!(
        pair.transmitter()
            .send_segmented(54, 1400, 34, 16, false, |buffer| {
                for (index, byte) in buffer[..length].iter_mut().enumerate() {
                    *byte = index as u8;
                }
                buffer[50..52].copy_from_slice(&sum.to_be_bytes());
                Some(length)
            })
    );
    pair.flush();
    {
        let state = model.state();
        let sent = state.sent.last().unwrap();
        // Its payload, its segments' size, its headers, and two data descriptors, of 16,383 bytes at most each.
        assert_eq!(sent.segmentation, Some(((length - 54) as u32, 1400, 54, 2)));
        assert_eq!(sent.frame.len(), length);
        assert_eq!(sent.frame[100], 100);
        assert_eq!(sent.frame[19_999], (19_999 % 256) as u8);
        assert_ne!(sent.flags & (1 << 6), 0, "its checksums completed");
        // The burst's TCP length taken out of the sum, which the device adds each segment's to.
        assert_eq!(
            sent.frame[50..52],
            less(sum, (length - 34) as u16).to_be_bytes()
        );
    }
    // Completed, its large buffer is free again: as many bursts as large buffers, and then none, until one completes.
    assert!(pair.reclaim() >= 1);
    model.state().holding = true;
    let mut bursts = 0;
    while pair
        .transmitter()
        .send_segmented(54, 1400, 34, 16, false, |_| Some(3000))
    {
        bursts += 1;
    }
    let tags = (256 - 256 / 32) / 2;
    assert_eq!(bursts, tags / 4);
    assert_eq!(pair.statistics().refused, 1);
    assert_eq!(pair.statistics().bursts, 1 + bursts as u64);
    // A burst not written takes nothing; one written longer than a large buffer is cut to it; and a checksum beyond the buffer is left.
    model.state().holding = false;
    model.state().complete_transmit(0, PACKET, 300);
    let tag = (tags - tags / 4) as u16;
    model.state().complete_transmit(0, PACKET, tag);
    pair.reclaim();
    assert!(
        pair.transmitter()
            .send_segmented(54, 1400, 34, 16, false, |_| None)
    );
    assert!(
        pair.transmitter()
            .send_segmented(54, 1400, 65_536, 0, false, |_| Some(70_000))
    );
    pair.flush();
    let state = model.state();
    let sent = state.sent.last().unwrap();
    assert_eq!(sent.frame.len(), 65_536);
    assert_eq!(sent.segmentation, Some((65_536 - 54, 1400, 54, 5)));
}

#[test]
fn takes_frames_whose_pieces_span_the_descriptors_it_allows() {
    use crate::dqo::fits;
    // A frame: its headers and nine pieces, ten descriptors; one more piece is too many.
    assert_eq!(fits([100; 9], None), Some(9));
    assert_eq!(fits([100; 10], None), None);
    // A piece longer than a descriptor gives takes two.
    assert_eq!(fits([20_000], None), Some(2));
    // A burst: each segment's payload spans at most nine descriptors, however many the burst has.
    assert_eq!(fits([4096; 16], Some(1400)), Some(16));
    assert_eq!(fits([100; 30], Some(1400)), None);
    assert_eq!(fits([150; 30], Some(1400)), None);
    assert_eq!(fits([200; 30], Some(1400)), Some(30));
    // A piece across segments: the one it ends in spans it first, and those it covers whole, it alone.
    assert_eq!(fits([100, 3000, 100, 100], Some(1400)), Some(4));
    assert_eq!(
        fits(
            [1300, 3000, 100, 100, 100, 100, 100, 100, 100, 100, 100],
            Some(1400)
        ),
        None
    );
    assert_eq!(
        fits(
            [1300, 3000, 100, 100, 100, 100, 100, 100, 100, 100],
            Some(1400)
        ),
        Some(10)
    );
}

#[test]
fn transmits_payloads_from_where_they_are_until_completed() {
    use crate::{Gathered, Hardware, Hold};
    use std::sync::Arc;
    let ring = Descriptor {
        transmit_entries: 256,
        ..descriptor()
    };
    let model = Model::new(4, 4, ring.bytes());
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    // The payload, in memory the device reaches, in two pieces, held by an owner whose release is seen.
    let memory = model.allocate(32 * 1024).unwrap();
    let payload = frame(20_000, 3);
    // SAFETY: Memory just allocated, which nothing else uses.
    unsafe { memory.slice_mut(0, payload.len()) }.copy_from_slice(&payload);
    let pieces = [
        (memory.address(), 8_000),
        (memory.address() + 8_000, 12_000),
    ];
    let owner = Arc::new(7u32);
    let released = Arc::downgrade(&owner);
    let headers = |buffer: &mut [u8]| {
        buffer[..54].copy_from_slice(&frame(54, 100));
        54
    };
    // A frame of them, and its checksum the device's to complete.
    model.state().holding = true;
    let hold: Hold = owner;
    assert_eq!(
        pair.transmitter()
            .send_gathered(headers, &pieces[..1], [hold.clone()], None),
        Gathered::Sent
    );
    pair.flush();
    {
        let state = model.state();
        let sent = state.sent.last().unwrap();
        assert_eq!(sent.frame[..54], frame(54, 100)[..]);
        assert_eq!(sent.frame[54..], payload[..8_000]);
        assert_ne!(sent.flags & (1 << 6), 0, "its checksum completed");
        assert_eq!(sent.segmentation, None);
    }
    // A burst of them, its pseudo-header's sum less the burst's TCP length, as for a copied burst.
    let sum = 0x1234u16;
    let burst_headers = move |buffer: &mut [u8]| {
        buffer[..54].copy_from_slice(&frame(54, 100));
        buffer[50..52].copy_from_slice(&sum.to_be_bytes());
        54
    };
    assert_eq!(
        pair.transmitter()
            .send_gathered(burst_headers, &pieces, [hold], Some((54, 1400, 34, 16))),
        Gathered::Sent
    );
    pair.flush();
    {
        let state = model.state();
        let sent = state.sent.last().unwrap();
        // Its payload, segments' size, headers, and descriptors: the headers', and the pieces', the second in one of 12,000 bytes.
        assert_eq!(sent.segmentation, Some((20_000, 1400, 54, 3)));
        assert_eq!(sent.frame[54..], payload[..]);
        assert_eq!(
            sent.frame[50..52],
            less(sum, (20_054 - 34) as u16).to_be_bytes()
        );
    }
    // Held while the device holds the frames; released as it completes them: the small buffers' tags, from the first.
    assert!(released.upgrade().is_some());
    // The first missed, which the device may still send: held until re-injected.
    model.state().complete_transmit(0, MISS, 0);
    model.state().complete_transmit(0, PACKET, 1);
    pair.reclaim();
    assert!(released.upgrade().is_some(), "held while missed");
    model.state().complete_transmit(0, REINJECTION, 0);
    model.state().holding = false;
    pair.reclaim();
    assert!(released.upgrade().is_none(), "released once completed");
    assert_eq!(pair.statistics().bursts, 1);
    // Pieces spanning more descriptors than the device allows: for the caller to copy.
    let many = [(memory.address(), 100); 10];
    assert_eq!(
        pair.transmitter().send_gathered(headers, &many, [], None),
        Gathered::Unfit
    );
    // No room, once the ring or the small buffers are all in flight.
    model.state().holding = true;
    let refused = pair.statistics().refused;
    let outcome = loop {
        match pair
            .transmitter()
            .send_gathered(headers, &pieces[..1], [], None)
        {
            Gathered::Sent => {}
            outcome => break outcome,
        }
    };
    assert_eq!(outcome, Gathered::Full);
    assert_eq!(pair.statistics().refused, refused + 1);
}
