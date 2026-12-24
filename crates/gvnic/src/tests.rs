// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The driver against the model of the device: setting it up as Linux's driver does, sending and receiving through its queues, its interrupts, and each way it can fail.

use crate::model::{Descriptor, INTERRUPT_DOORBELLS, Model, RECEIVE_DOORBELLS, TRANSMIT_DOORBELLS};
use crate::{Doorbells, Error, Format, Gvnic, Memory, POLLS, admin, start};
use std::vec::Vec;
use std::{format, vec};

const ACKNOWLEDGE_EVENT: u32 = (1 << 31) | (1 << 29);
const MASK: u32 = 1 << 30;

/// A device of 4 transmit and 4 receive queues, describing itself with `descriptor`.
fn device(descriptor: Descriptor) -> Model {
    Model::new(4, 4, descriptor.bytes())
}

/// The device set up, of revision 0, with 5 MSI-X entries, 4 notification blocks, and so 2 queue pairs at most.
fn started(model: &Model, pairs: usize) -> Gvnic<Model> {
    start(model.clone(), 0, 5, pairs).expect("started")
}

/// A frame of `length` bytes, each its index plus `seed`.
fn frame(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| (index as u8).wrapping_add(seed))
        .collect()
}

#[test]
fn sets_up_queue_pairs_as_linux_does() {
    let model = device(Descriptor::default());
    let gvnic = started(&model, 4);
    assert_eq!(gvnic.description.mac, [0x42, 0x01, 0x0a, 0x80, 0x00, 0x02]);
    assert_eq!(gvnic.description.mtu, 1460);
    assert!(gvnic.description.options.is_empty());
    assert_eq!(gvnic.blocks, 4);
    assert!(gvnic.link);
    // Bounded by the notification blocks, half for each kind of queue.
    assert_eq!(gvnic.pairs.len(), 2);
    assert_eq!(gvnic.pairs[0].entries(), [0, 2]);
    assert_eq!(gvnic.pairs[1].entries(), [1, 3]);
    assert_eq!(
        gvnic.pairs[1].doorbells(),
        Doorbells {
            transmit: TRANSMIT_DOORBELLS + 1,
            counter: 1,
            receive: RECEIVE_DOORBELLS + 1,
            interrupts: [INTERRUPT_DOORBELLS + 1, INTERRUPT_DOORBELLS + 3],
        }
    );
    let state = model.state();
    assert_eq!(
        state.version,
        concat!("GVE-base-kernel-", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
    assert_ne!(state.admin_page, 0);
    assert_eq!(state.admin_base, 0);
    use admin::*;
    assert_eq!(
        state.commands,
        [
            VERIFY_DRIVER_COMPATIBILITY,
            DESCRIBE_DEVICE,
            CONFIGURE_DEVICE_RESOURCES,
            REGISTER_PAGE_LIST,
            REGISTER_PAGE_LIST,
            REGISTER_PAGE_LIST,
            REGISTER_PAGE_LIST,
            CREATE_TRANSMIT_QUEUE,
            CREATE_TRANSMIT_QUEUE,
            CREATE_RECEIVE_QUEUE,
            CREATE_RECEIVE_QUEUE,
        ]
    );
    let (_, _, counters, blocks, stride, first, format) = state.resources.expect("resources");
    assert_eq!(
        (counters, blocks, stride, first, format),
        (4, 4, 64, 0, GQI_QPL)
    );
    // Transmit queues' lists by their numbers, receive queues' after as many as the blocks allow, as Linux numbers them; pages each of their own.
    assert_eq!(
        state.lists.keys().copied().collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert_eq!(state.lists[&0].len(), 4);
    assert_eq!(state.lists[&2].len(), 8);
    assert!(state.page_sizes.iter().all(|&size| size == 4096));
    for (index, queue) in state.transmit.iter().enumerate() {
        assert_eq!(
            (queue.index, queue.block, queue.list, queue.size),
            (index as u32, index as u32, index as u32, 16)
        );
    }
    for (index, queue) in state.receive.iter().enumerate() {
        let index = index as u32;
        assert_eq!(
            (queue.index, queue.block, queue.list),
            (index, 2 + index, 2 + index)
        );
        assert_eq!((queue.size, queue.buffer, queue.filled), (8, 2048, 8));
    }
    // Every interrupt masked.
    for block in 0..4 {
        assert_eq!(state.doorbells[&(INTERRUPT_DOORBELLS + block)], MASK);
    }
}

#[test]
fn says_what_it_can_do_and_goes_on_if_refused() {
    let model = device(Descriptor::default());
    started(&model, 1);
    {
        let state = model.state();
        let information = &state.driver_info;
        assert_eq!(information[0], 1);
        assert_eq!(&information[16..24], &0x19u64.to_be_bytes());
        assert_eq!(&information[48..59], b"base-kernel");
        assert_eq!(state.notes, ["the device took the driver's capabilities"]);
    }
    let model = device(Descriptor::default());
    model
        .state()
        .failures
        .insert(admin::VERIFY_DRIVER_COMPATIBILITY, 0xFFFF_FFFE);
    started(&model, 1);
    assert_eq!(
        model.state().notes,
        ["the device refused the driver's capabilities, with status 0xfffffffe"]
    );
    let model = device(Descriptor::default());
    model.state().hangs = Some(admin::VERIFY_DRIVER_COMPATIBILITY);
    assert_eq!(start(model, 0, 5, 1).err(), Some(Error::Timeout(0xF)));
}

#[test]
fn says_whether_its_link_was_up() {
    let model = device(Descriptor::default());
    model.state().link = false;
    assert!(!started(&model, 1).link);
}

#[test]
fn gives_a_later_revision_its_admin_queue_by_address() {
    let model = device(Descriptor::default());
    model.state().next_address = 1 << 44;
    start(model.clone(), 1, 5, 1).expect("started");
    let state = model.state();
    assert_eq!(state.admin_base, 1 << 44);
    assert_eq!(state.admin_length, 4096);
    assert_eq!(state.driver_status, 1);
    assert_eq!(state.admin_page, 0);
}

#[test]
fn has_as_many_queue_pairs_as_everything_allows() {
    let pairs = |model: Model, asked| started(&model, asked).pairs.len();
    assert_eq!(pairs(device(Descriptor::default()), 1), 1);
    assert_eq!(pairs(device(Descriptor::default()), 0), 1);
    let preferring = Descriptor {
        default_queues: 1,
        ..Descriptor::default()
    };
    assert_eq!(pairs(device(preferring), 2), 1);
    assert_eq!(pairs(Model::new(1, 4, Descriptor::default().bytes()), 2), 1);
    assert_eq!(pairs(Model::new(4, 1, Descriptor::default().bytes()), 2), 1);
    // A pair's 4 transmit pages and 8 receive pages, once.
    let pages = Descriptor {
        registered_pages: 23,
        ..Descriptor::default()
    };
    assert_eq!(pairs(device(pages), 2), 1);
}

#[test]
fn sends_frames_padded_and_checksummed() {
    let model = device(Descriptor::default());
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    // Every buffer used once with a long frame, so that the next short one finds the first dirty.
    for _ in 0..8 {
        assert!(pair.transmitter().send(|buffer| {
            buffer[..100].fill(0xFF);
            Some(100)
        }));
        pair.flush();
    }
    assert_eq!(pair.reclaim(), 8);
    let short = frame(42, 0);
    let mut transmitter = pair.transmitter();
    assert!(transmitter.completes_checksums());
    assert!(transmitter.send(|buffer| {
        assert_eq!(buffer.len(), 2048);
        buffer[..42].copy_from_slice(&short);
        Some(42)
    }));
    let long = frame(100, 7);
    assert!(transmitter.send_checksummed(34, 16, |buffer| {
        buffer[..100].copy_from_slice(&long);
        Some(100)
    }));
    // Nothing sent until the flush.
    assert_eq!(model.state().sent.len(), 8);
    pair.flush();
    {
        let state = model.state();
        let sent = &state.sent[8..];
        let mut padded = short.clone();
        padded.resize(60, 0);
        assert_eq!(
            (sent[0].frame.as_slice(), sent[0].flags),
            (padded.as_slice(), 0)
        );
        assert_eq!(sent[1].frame, long);
        assert_eq!(
            (sent[1].flags, sent[1].checksum, sent[1].segment),
            (1, 8, 17)
        );
        assert_eq!(state.doorbells[&TRANSMIT_DOORBELLS], 10);
    }
    assert_eq!(pair.reclaim(), 2);
    assert_eq!(pair.reclaim(), 0);
    // A flush with nothing posted rings nothing.
    model.state().doorbells.clear();
    pair.flush();
    assert!(model.state().doorbells.is_empty());
}

#[test]
fn sends_no_more_than_its_ring_and_pages_hold() {
    let model = device(Descriptor::default());
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    // Its 4 pages hold too few bursts for it to cut them.
    assert!(!pair.segments());
    model.state().holding = true;
    // Short frames, 64 bytes of the pages each: as many as the ring's 16 descriptors.
    for _ in 0..16 {
        assert!(pair.transmitter().send(|_| Some(60)));
    }
    assert!(!pair.transmitter().send(|_| Some(60)));
    pair.flush();
    assert_eq!(pair.reclaim(), 0);
    model.state().finish(0);
    assert_eq!(pair.reclaim(), 16);
    // Full frames, 1536 bytes each, from the pages' beginning again, as none is in flight: ten, and an eleventh would need the 1024 bytes before the pages' end, and 2048 from their beginning, of the 1024 left.
    for index in 0..10 {
        assert!(pair.transmitter().send(|buffer| {
            buffer[..1514].copy_from_slice(&frame(1514, index));
            Some(1514)
        }));
    }
    assert!(!pair.transmitter().send(|_| Some(1514)));
    pair.flush();
    // Five of them finished, of the 26 descriptors sent: their room back, and the next frame, past what is left before the pages' end, from their beginning, after the others still in flight.
    model.state().finish_to(0, 21);
    assert_eq!(pair.reclaim(), 5);
    assert!(pair.transmitter().send(|buffer| {
        buffer[..1514].copy_from_slice(&frame(1514, 10));
        Some(1514)
    }));
    // A frame not written sends nothing, and one written too long is cut to its buffer.
    assert!(pair.transmitter().send(|_| None));
    assert!(pair.transmitter().send(|_| Some(3000)));
    pair.flush();
    assert_eq!(
        pair.statistics(),
        crate::Statistics {
            sent: 28,
            refused: 2,
            completed: 21,
            ..crate::Statistics::default()
        }
    );
    let state = model.state();
    assert_eq!(state.sent.len(), 28);
    for index in 0..11 {
        assert_eq!(state.sent[16 + index].frame, frame(1514, index as u8));
    }
    assert_eq!(state.sent[27].frame.len(), 2048);
}

#[test]
fn receives_frames_round_its_ring() {
    let model = device(Descriptor::default());
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    let mut received = Vec::new();
    assert_eq!(
        pair.receive(64, |frame, _, _| received.push(frame.to_vec())),
        0
    );
    // Past the ring's 8 descriptors and the sequence numbers' 7, more than twice.
    for index in 0..20u8 {
        assert!(model.state().deliver(0, &frame(64, index), 0));
        assert_eq!(
            pair.receive(64, |frame, verified, _| {
                // GQI's device never says a checksum needs no verifying.
                assert!(!verified);
                received.push(frame.to_vec())
            }),
            1
        );
    }
    assert_eq!(
        received,
        (0..20).map(|index| frame(64, index)).collect::<Vec<_>>()
    );
    assert_eq!(model.state().doorbells[&RECEIVE_DOORBELLS], 28);
}

#[test]
fn receives_no_more_than_its_limit_or_its_pages() {
    let model = device(Descriptor::default());
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    for index in 0..8 {
        assert!(model.state().deliver(0, &frame(80, index), 0));
    }
    // The device has no page left until the driver returns some.
    assert!(!model.state().deliver(0, &frame(80, 8), 0));
    assert_eq!(pair.receive(3, |_, _, _| {}), 3);
    assert_eq!(pair.receive(64, |_, _, _| {}), 5);
    assert!(model.state().deliver(0, &frame(80, 8), 0));
}

#[test]
fn answers_through_the_transmitter_it_is_given() {
    let model = device(Descriptor::default());
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    model.state().deliver(0, &frame(70, 1), 0);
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
fn drops_frames_with_errors_or_spanning_descriptors() {
    let model = device(Descriptor::default());
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    const ERROR: u16 = 1 << 11;
    const CONTINUES: u16 = 1 << 13;
    {
        let mut state = model.state();
        state.deliver(0, &frame(64, 0), ERROR);
        state.deliver(0, &frame(64, 1), CONTINUES);
        state.deliver(0, &frame(64, 2), CONTINUES);
        state.deliver(0, &frame(64, 3), 0);
        // Too short to be a frame, and too long for its buffer.
        state.deliver(0, &[], 0);
        state.deliver(0, &frame(2047, 4), 0);
        state.deliver(0, &frame(64, 5), 0);
    }
    let mut received = Vec::new();
    assert_eq!(
        pair.receive(64, |frame, _, _| received.push(frame.to_vec())),
        7
    );
    assert_eq!(received, [frame(64, 5)]);
    assert_eq!(
        (pair.statistics().received, pair.statistics().dropped),
        (1, 6)
    );
    // The first of each reason, said once.
    let said: Vec<_> = model
        .state()
        .notes
        .iter()
        .filter_map(|note| {
            note.strip_prefix("queue pair 0's receive descriptor ")?
                .split_once(", and is dropped")
                .map(|(why, _)| std::string::String::from(why))
        })
        .collect();
    assert_eq!(
        said,
        [
            "says it has an error",
            "spans descriptors",
            "has a length beyond its buffer"
        ]
    );
}

#[test]
fn unmasks_interrupts_unless_their_events_are_here() {
    let model = device(Descriptor::default());
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    let last = |block: u32| model.state().doorbells[&(INTERRUPT_DOORBELLS + block)];
    assert!(pair.enable_receive_interrupts());
    assert_eq!(last(2), ACKNOWLEDGE_EVENT);
    pair.disable_receive_interrupts();
    assert_eq!(last(2), MASK);
    model.state().deliver(0, &frame(64, 0), 0);
    assert!(!pair.enable_receive_interrupts());
    assert_eq!(last(2), MASK);
    assert!(pair.enable_transmit_interrupts());
    assert_eq!(last(0), ACKNOWLEDGE_EVENT);
    pair.disable_transmit_interrupts();
    assert_eq!(last(0), MASK);
    pair.transmitter().send(|_| Some(60));
    pair.flush();
    assert!(!pair.enable_transmit_interrupts());
    assert_eq!(last(0), MASK);
    assert_eq!(pair.reclaim(), 1);
    assert!(pair.enable_transmit_interrupts());
}

#[test]
fn needs_msix_entries_for_a_queue_pair() {
    for entries in [0, 1, 2] {
        let model = device(Descriptor::default());
        assert_eq!(
            start(model.clone(), 0, entries, 1).err(),
            Some(Error::Unusable(
                "the device has too few MSI-X entries for a queue pair"
            ))
        );
        assert!(model.state().version.is_empty());
    }
}

#[test]
fn fails_wherever_memory_runs_out_and_resets_the_device() {
    let model = device(Descriptor::default());
    started(&model, 2);
    let allocations = model.state().pauses as usize;
    assert_eq!(allocations, 0);
    // Count the allocations a setup makes, then run out at each.
    let counting = device(Descriptor::default());
    counting.state().allocations = Some(usize::MAX);
    started(&counting, 2);
    let made = usize::MAX - counting.state().allocations.unwrap();
    for allowed in 0..made {
        let model = device(Descriptor::default());
        model.state().allocations = Some(allowed);
        assert_eq!(start(model.clone(), 0, 5, 2).err(), Some(Error::NoMemory));
        // Once the admin queue runs, the device is reset.
        assert_eq!(model.state().reset, allowed > 0);
    }
}

#[test]
fn refuses_an_admin_queue_out_of_reach() {
    let model = device(Descriptor::default());
    model.state().next_address = 1 << 44;
    assert_eq!(
        start(model, 0, 5, 1).err(),
        Some(Error::Unusable(
            "the admin queue is out of the device's reach"
        ))
    );
}

#[test]
fn fails_with_each_command_the_device_fails() {
    for command in [1, 2, 3, 5, 6] {
        for revision in [0, 1] {
            let model = device(Descriptor::default());
            model.state().failures.insert(command, 0xFFFF_FFF7);
            assert_eq!(
                start(model.clone(), revision, 5, 1).err(),
                Some(Error::Failed {
                    command,
                    status: 0xFFFF_FFF7
                })
            );
            assert!(model.state().reset);
        }
    }
}

#[test]
fn waits_for_slow_commands() {
    let model = device(Descriptor::default());
    model.state().slowness = 3;
    assert_eq!(started(&model, 1).pairs.len(), 1);
    // Each command but the last waited 3 pauses before the next could finish.
    assert_eq!(model.state().pauses, 3 * 6);
}

#[test]
fn gives_up_on_a_command_that_never_finishes() {
    let model = device(Descriptor::default());
    model.state().hangs = Some(admin::DESCRIBE_DEVICE);
    assert_eq!(start(model.clone(), 0, 5, 1).err(), Some(Error::Timeout(1)));
    let state = model.state();
    assert_eq!(state.pauses, u64::from(POLLS));
    assert!(state.reset);
}

#[test]
fn gives_up_on_a_reset_that_never_completes() {
    for revision in [0, 1] {
        let model = device(Descriptor::default());
        model
            .state()
            .failures
            .insert(admin::DESCRIBE_DEVICE, 0xFFFF_FFFF);
        model.state().stuck = true;
        assert!(start(model.clone(), revision, 5, 1).is_err());
        let state = model.state();
        assert_eq!(state.pauses, u64::from(POLLS));
        assert!(!state.reset);
    }
}

#[test]
fn does_not_start_again_when_the_device_is_not_reset() {
    for revision in [0, 1] {
        let model = device(Descriptor::default());
        let description = start(model.clone(), revision, 5, 1).unwrap().description;
        model.state().stuck = true;
        assert_eq!(
            crate::restart(
                model.clone(),
                revision,
                5,
                1,
                crate::Intervals::default(),
                &description
            )
            .err(),
            Some(Error::NotReset)
        );
    }
}

#[test]
fn refuses_a_counter_the_device_does_not_have() {
    let model = device(Descriptor::default());
    model.state().counter_offset = 4;
    assert_eq!(
        start(model, 0, 5, 1).err(),
        Some(Error::Unusable(
            "the device gave a transmit queue a counter it does not have"
        ))
    );
}

#[test]
fn refuses_a_device_with_room_for_no_queue_pair() {
    let none = "the device has room for no queue pair: no queues, or too few pages";
    let model = Model::new(0, 4, Descriptor::default().bytes());
    assert_eq!(start(model, 0, 5, 1).err(), Some(Error::Unusable(none)));
    let pages = Descriptor {
        registered_pages: 11,
        ..Descriptor::default()
    };
    assert_eq!(
        start(device(pages), 0, 5, 1).err(),
        Some(Error::Unusable(none))
    );
}

/// What setting up a device described by `descriptor`'s bytes, changed by `change`, gives.
fn described(descriptor: Descriptor, change: impl FnOnce(&mut Vec<u8>)) -> Result<usize, Error> {
    let mut bytes = descriptor.bytes();
    change(&mut bytes);
    start(Model::new(4, 4, bytes), 0, 5, 1).map(|gvnic| gvnic.pairs.len())
}

#[test]
fn refuses_a_descriptor_of_a_length_out_of_range() {
    let error = Err(Error::Unusable(
        "the device's descriptor has a length out of range",
    ));
    for total in [39u16, 4097] {
        assert_eq!(
            described(Descriptor::default(), |bytes| bytes[32..34]
                .copy_from_slice(&total.to_be_bytes())),
            error
        );
    }
}

#[test]
fn refuses_options_past_the_descriptor() {
    let error = Err(Error::Unusable(
        "the device's options run past its descriptor",
    ));
    let one = Descriptor {
        options: vec![(0x3, vec![0; 4])],
        ..Descriptor::default()
    };
    // An option's bytes past the end, and its header.
    assert_eq!(
        described(one, |bytes| bytes[32..34]
            .copy_from_slice(&50u16.to_be_bytes())),
        error
    );
    let one = Descriptor {
        options: vec![(0x3, vec![0; 4])],
        ..Descriptor::default()
    };
    assert_eq!(
        described(one, |bytes| bytes[32..34]
            .copy_from_slice(&44u16.to_be_bytes())),
        error
    );
}

#[test]
fn chooses_dqo_with_raw_addressing_first_and_else_gqi_with_queue_page_lists() {
    let with = |options: Vec<(u16, Vec<u8>)>| {
        let model = device(Descriptor {
            transmit_entries: 64,
            receive_entries: 64,
            options,
            ..Descriptor::default()
        });
        start(model, 0, 5, 1).map(|gvnic| gvnic.description.format)
    };
    // DQO with raw addressing, beside GQI's or not.
    assert_eq!(with(vec![(0x4, vec![0; 8])]), Ok(Format::Dqo));
    assert_eq!(
        with(vec![(0x3, vec![0; 4]), (0x4, vec![0; 8])]),
        Ok(Format::Dqo)
    );
    // DQO with queue page lists, alone, the driver lacks.
    assert_eq!(
        with(vec![(0x7, vec![0; 8])]),
        Err(Error::Unusable(
            "the device has DQO's queues with queue page lists alone, which the driver lacks"
        ))
    );
    // Any of GQI's formats, as Linux's elder drivers took it, beside DQO's with queue page lists or not; and options for other things, which are ignored.
    for gqi in [0x1, 0x2, 0x3] {
        assert_eq!(with(vec![(gqi, vec![0; 4])]), Ok(Format::Gqi));
        assert_eq!(
            with(vec![(0x7, vec![0; 8]), (gqi, vec![0; 4])]),
            Ok(Format::Gqi)
        );
    }
    assert_eq!(with(vec![(0x8, vec![0; 8])]), Ok(Format::Gqi));
}

#[test]
fn refuses_rings_that_are_not_powers_of_two_and_queues_without_pages() {
    let rings = Err(Error::Unusable(
        "the device's rings are not powers of two of 2 or more",
    ));
    let transmit = Descriptor {
        transmit_entries: 12,
        ..Descriptor::default()
    };
    assert_eq!(described(transmit, |_| {}), rings);
    let receive = Descriptor {
        receive_entries: 1,
        ..Descriptor::default()
    };
    assert_eq!(described(receive, |_| {}), rings);
    let pages = Descriptor {
        transmit_pages: 0,
        ..Descriptor::default()
    };
    assert_eq!(
        described(pages, |_| {}),
        Err(Error::Unusable("the device gives transmit queues no pages"))
    );
}

#[test]
fn says_what_options_the_device_offered() {
    let model = device(Descriptor {
        options: vec![(0x2, vec![0; 4]), (0x6, vec![0; 8])],
        ..Descriptor::default()
    });
    assert_eq!(started(&model, 1).description.options, [0x2, 0x6]);
}

#[test]
fn refuses_a_device_without_counters() {
    let counters = Descriptor {
        counters: 0,
        ..Descriptor::default()
    };
    assert_eq!(
        described(counters, |_| {}),
        Err(Error::Unusable(
            "the device has no counters for transmit queues"
        ))
    );
}

#[test]
fn refuses_doorbells_beyond_their_bar() {
    // The first pair's transmit queue's doorbell, its receive queue's, and its blocks' interrupts', each named beyond.
    for wild in [
        TRANSMIT_DOORBELLS,
        RECEIVE_DOORBELLS,
        INTERRUPT_DOORBELLS,
        INTERRUPT_DOORBELLS + 2,
    ] {
        let model = device(Descriptor::default());
        model.state().wild_doorbell = Some(wild);
        assert_eq!(
            start(model.clone(), 0, 5, 1).err(),
            Some(Error::Doorbell {
                index: 0x400,
                limit: 0x400
            })
        );
        assert!(model.state().reset);
    }
}

#[test]
fn has_no_more_receive_descriptors_than_pages() {
    let model = device(Descriptor {
        receive_pages: 4,
        ..Descriptor::default()
    });
    started(&model, 1);
    assert_eq!(model.state().receive[0].size, 4);
}

#[test]
fn says_why_it_cannot_be_used() {
    let messages = [
        (Error::NoMemory, "out of memory for the device"),
        (
            Error::Timeout(1),
            "the device did not finish DESCRIBE_DEVICE in time",
        ),
        (
            Error::Failed {
                command: 2,
                status: 0xFFFF_FFF7,
            },
            "the device failed CONFIGURE_DEVICE_RESOURCES, with status 0xfffffff7",
        ),
        (
            Error::Timeout(3),
            "the device did not finish REGISTER_PAGE_LIST in time",
        ),
        (
            Error::Timeout(5),
            "the device did not finish CREATE_TX_QUEUE in time",
        ),
        (
            Error::Timeout(6),
            "the device did not finish CREATE_RX_QUEUE in time",
        ),
        (
            Error::Timeout(0xF),
            "the device did not finish VERIFY_DRIVER_COMPATIBILITY in time",
        ),
        (
            Error::Timeout(0x99),
            "the device did not finish an admin command in time",
        ),
        (Error::Unusable("why"), "why"),
        (
            Error::Doorbell {
                index: 0x400,
                limit: 0x400,
            },
            "the device named doorbell 0x400, beyond its BAR's 0x400",
        ),
        (
            Error::Changed,
            "the device came back from its reset with another format, MTU, MAC address or number of queue pairs",
        ),
        (
            Error::NotReset,
            "the device did not say in time that it was reset, so may still reach its memory",
        ),
    ];
    for (error, message) in messages {
        assert_eq!(format!("{error}"), message);
    }
}

#[test]
fn says_where_its_memory_is() {
    let mut bytes = [0u8; 16];
    // SAFETY: The array outlives the memory's use.
    let memory = unsafe { Memory::new(bytes.as_mut_ptr(), 0x1000, 16) };
    assert_eq!((memory.address(), memory.size()), (0x1000, 16));
    let part = memory.part(8, 8);
    assert_eq!((part.address(), part.size()), (0x1008, 8));
}

#[test]
#[should_panic(expected = "8 bytes at 12 are outside the device's memory of 16, or unaligned")]
fn keeps_within_its_memory() {
    let mut bytes = [0u8; 16];
    // SAFETY: The array outlives the memory's use.
    let memory = unsafe { Memory::new(bytes.as_mut_ptr(), 0x1000, 16) };
    memory.part(12, 8);
}

#[test]
fn starts_again_when_the_device_asks_to_be_reset() {
    for revision in [0, 1] {
        let model = device(Descriptor::default());
        let gvnic = start(model.clone(), revision, 5, 2).unwrap();
        assert!(!crate::reset_requested(crate::status(&model)));
        model.state().reset_requested = true;
        assert!(crate::reset_requested(crate::status(&model)));
        let sent = model.state().sent.len();
        let description = gvnic.description.clone();
        drop(gvnic);
        let mut gvnic = crate::restart(
            model.clone(),
            revision,
            5,
            2,
            crate::Intervals::default(),
            &description,
        )
        .unwrap();
        assert!(
            !crate::reset_requested(crate::status(&model)),
            "the reset answers the request"
        );
        // New queues, which carry frames as the first did.
        assert_eq!(gvnic.pairs.len(), 2);
        let pair = &mut gvnic.pairs[0];
        assert!(pair.transmitter().send(|_| Some(60)));
        pair.flush();
        assert_eq!(model.state().sent.len(), sent + 1);
    }
}

#[test]
fn refuses_a_device_that_comes_back_otherwise() {
    for revision in [0, 1] {
        let model = device(Descriptor::default());
        let description = start(model.clone(), revision, 5, 2).unwrap().description;
        // Another MTU.
        model.state().descriptor = Descriptor {
            mtu: 1400,
            ..Descriptor::default()
        }
        .bytes();
        assert_eq!(
            crate::restart(
                model.clone(),
                revision,
                5,
                2,
                crate::Intervals::default(),
                &description
            )
            .err(),
            Some(Error::Changed)
        );
        assert!(model.state().reset, "reset again, reaching nothing");
        // As it was, but with fewer queue pairs than the network has shards.
        model.state().descriptor = Descriptor::default().bytes();
        assert_eq!(
            crate::restart(
                model.clone(),
                revision,
                3,
                2,
                crate::Intervals::default(),
                &description
            )
            .err(),
            Some(Error::Changed)
        );
        // Reset, but failing to set up after.
        model
            .state()
            .failures
            .insert(admin::DESCRIBE_DEVICE, 0xFFFF_FFFF);
        assert!(matches!(
            crate::restart(
                model.clone(),
                revision,
                5,
                2,
                crate::Intervals::default(),
                &description
            ),
            Err(Error::Failed { .. })
        ));
    }
}

#[test]
fn copies_payloads_that_gqi_cannot_transmit_from_where_they_are() {
    let model = device(Descriptor::default());
    let mut gvnic = started(&model, 1);
    // Its device reads only from its registered pages: the frame is the caller's to copy.
    assert_eq!(
        gvnic.pairs[0]
            .transmitter()
            .send_gathered(|_| 54, &[(0, 100)], [], None),
        crate::Gathered::Unfit
    );
}

#[test]
fn hands_bursts_to_the_device_to_cut_where_its_pages_hold_them() {
    // 64 pages: four bursts' room, the least a queue cuts bursts with.
    let model = device(Descriptor {
        transmit_pages: 64,
        ..Descriptor::default()
    });
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    assert!(pair.segments());
    model.state().holding = true;
    // A burst's headers, of the family `ethertype` says, its pseudo-header's sum where its TCP checksum goes, `start + 16` bytes in, and its payload.
    let sum = 0x1234u16;
    let burst = |ethertype: u16, start: usize, payload: usize| {
        move |buffer: &mut [u8]| {
            let headers = start + 20;
            buffer[..headers].copy_from_slice(&frame(headers, 1));
            buffer[12..14].copy_from_slice(&ethertype.to_be_bytes());
            buffer[start + 16..start + 18].copy_from_slice(&sum.to_be_bytes());
            buffer[headers..headers + payload].copy_from_slice(&frame(payload, 7));
            Some(headers + payload)
        }
    };
    assert!(
        pair.transmitter()
            .send_segmented(54, 1448, 34, 16, false, burst(0x0800, 34, 20_000))
    );
    assert!(
        pair.transmitter()
            .send_segmented(74, 1428, 54, 16, true, burst(0x86DD, 54, 30_000))
    );
    pair.flush();
    {
        let state = model.state();
        let [ipv4, ipv6] = &state.sent[..] else {
            panic!("two bursts sent")
        };
        assert_eq!(ipv4.segmentation, Some((20_000, 1448, 54, 1)));
        assert_eq!(ipv6.segmentation, Some((30_000, 1428, 74, 1)));
        // Cut with their checksums completed, at offsets in 2-byte units, from the stack's sum over each burst's whole TCP length, as Linux gives it to GQI's device.
        for (sent, start, length) in [(ipv4, 34, 20_054), (ipv6, 54, 30_074)] {
            assert_eq!(sent.flags, 0x11);
            assert_eq!((sent.checksum, sent.segment), (8, (start / 2) as u8));
            let at = start + 16;
            let field = u16::from_be_bytes([sent.frame[at], sent.frame[at + 1]]);
            assert_eq!(field, sum);
            assert_eq!(sent.frame.len(), length);
            assert!(sent.frame[start + 20..] == frame(length - start - 20, 7)[..]);
        }
    }
    // As many as the pages hold: each takes a burst's room to be written into, and keeps what it was written into.
    let mut sent = 2;
    while pair
        .transmitter()
        .send_segmented(54, 1448, 34, 16, false, burst(0x0800, 34, 60_000))
    {
        sent += 1;
    }
    // 20,096 and 30,080 bytes, and three of 60,096: the sixth would start again at the pages' beginning, past the 31,680 bytes left before their end.
    assert_eq!(sent, 5);
    pair.flush();
    // The device finished: their room back, and from the pages' beginning again.
    model.state().finish(0);
    assert_eq!(pair.reclaim(), 5);
    for _ in 0..4 {
        assert!(pair.transmitter().send_segmented(
            54,
            1448,
            34,
            16,
            false,
            burst(0x0800, 34, 60_000)
        ));
    }
    // A burst not written sends nothing.
    pair.flush();
    model.state().finish(0);
    pair.reclaim();
    assert!(
        pair.transmitter()
            .send_segmented(54, 1448, 34, 16, false, |_| None)
    );
    let statistics = pair.statistics();
    assert_eq!(
        (statistics.sent, statistics.bursts, statistics.refused),
        (9, 9, 1)
    );
}

#[test]
fn makes_room_for_bursts_among_frames_in_order() {
    let model = device(Descriptor {
        transmit_pages: 64,
        ..Descriptor::default()
    });
    let mut gvnic = started(&model, 1);
    let pair = &mut gvnic.pairs[0];
    model.state().holding = true;
    let burst = |buffer: &mut [u8]| {
        buffer[..54].copy_from_slice(&frame(54, 1));
        buffer[54..60_054].copy_from_slice(&frame(60_000, 2));
        Some(60_054)
    };
    let short = |buffer: &mut [u8]| {
        buffer[..1514].copy_from_slice(&frame(1514, 3));
        Some(1514)
    };
    // Three bursts of 60,096 bytes, a frame of 1536, a burst, and a frame: 243,456 bytes in all, in 10 descriptors.
    for _ in 0..3 {
        assert!(
            pair.transmitter()
                .send_segmented(54, 1448, 34, 16, false, burst)
        );
    }
    assert!(pair.transmitter().send(short));
    assert!(
        pair.transmitter()
            .send_segmented(54, 1448, 34, 16, false, burst)
    );
    assert!(pair.transmitter().send(short));
    pair.flush();
    // A burst would start at the pages' beginning, past the 18,688 bytes before their end: room the first burst's finishing does not make enough of, but the second's does.
    assert!(
        !pair
            .transmitter()
            .send_segmented(54, 1448, 34, 16, false, burst)
    );
    model.state().finish_to(0, 1);
    assert_eq!(
        pair.reclaim(),
        0,
        "a burst finished with its last descriptor"
    );
    model.state().finish_to(0, 2);
    assert_eq!(pair.reclaim(), 1);
    assert!(
        !pair
            .transmitter()
            .send_segmented(54, 1448, 34, 16, false, burst)
    );
    model.state().finish_to(0, 4);
    assert_eq!(pair.reclaim(), 1);
    assert!(
        pair.transmitter()
            .send_segmented(54, 1448, 34, 16, false, burst)
    );
    pair.flush();
    let state = model.state();
    assert_eq!(state.sent.len(), 7);
    for sent in &state.sent {
        let expected: Vec<u8> = if sent.segmentation.is_some() {
            frame(54, 1).into_iter().chain(frame(60_000, 2)).collect()
        } else {
            frame(1514, 3)
        };
        assert!(sent.frame == expected);
    }
}
