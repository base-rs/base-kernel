// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The driver against the model of the device: setting it up as Linux's driver does, in host memory and in the device's, sending and receiving through its queues round their rings, its interrupts, and each way it can fail.

use crate::admin::{
    CREATE_CQ, CREATE_SQ, DEVICE_ATTRIBUTES, EVENTS, GET_FEATURE, HOST_INFO, LOW_LATENCY,
    MAX_QUEUES, MAX_QUEUES_EXTENDED, MTU, SET_FEATURE,
};
use crate::model::{DOORBELLS, Model, State, UNMASKS, Wild};
use crate::{Ena, Error, Memory, Placement, start};
use std::vec::Vec;
use std::{format, vec};

/// A device as `change` makes the model's default.
fn device(change: impl FnOnce(&mut State)) -> Model {
    let model = Model::default();
    change(&mut model.state());
    model
}

/// A device with low-latency queues, of room for 8 queues of 8 entries.
fn low_latency(state: &mut State) {
    state.features |= 1 << 4;
    state.device_memory = vec![0; 8 * 8 * 128];
}

/// The device set up, of revision 1, its registers read directly, with 3 MSI-X entries, and so 2 queue pairs at most.
fn started(model: &Model, pairs: usize) -> Ena<Model> {
    start(model.clone(), 1, 3, pairs).expect("started")
}

/// A frame of `length` bytes, each its index plus `seed`.
fn frame(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| (index as u8).wrapping_add(seed))
        .collect()
}

#[test]
fn sets_up_queues_in_host_memory_as_linux_does() {
    let model = device(|_| {});
    let ena = started(&model, 4);
    assert!(!ena.low_latency);
    assert_eq!((ena.transmit_depth, ena.receive_depth), (8, 8));
    assert_eq!(ena.description.mac, [0x0a, 0x1b, 0x2c, 0x3d, 0x4e, 0x5f]);
    assert_eq!(
        (ena.description.version, ena.description.controller),
        (2, 0x0001_0000)
    );
    assert_eq!(ena.description.max_mtu, 9216);
    // Bounded by the MSI-X entries after the device's own.
    assert_eq!(ena.pairs.len(), 2);
    assert_eq!(ena.pairs[1].entry(), 2);
    assert_eq!(
        ena.pairs[1].placement(),
        Placement {
            transmit_doorbell: DOORBELLS as usize + 4,
            receive_doorbell: DOORBELLS as usize + 12,
            transmit_unmask: UNMASKS as usize + 4,
            receive_unmask: UNMASKS as usize + 12,
            low_latency: None,
        }
    );
    let state = model.state();
    assert_eq!(state.resets, 1);
    assert_eq!(state.admin_capabilities, [0x0040_0020; 2]);
    assert_eq!(state.events_capabilities, 0x0040_0010);
    assert_eq!((state.events_head, state.interrupt_mask), (16, 1));
    assert_eq!(
        state.commands,
        [
            (SET_FEATURE, HOST_INFO),
            (GET_FEATURE, DEVICE_ATTRIBUTES),
            (GET_FEATURE, MAX_QUEUES_EXTENDED),
            (SET_FEATURE, EVENTS),
            (SET_FEATURE, MTU),
            (CREATE_CQ, 0),
            (CREATE_SQ, 0),
            (CREATE_CQ, 0),
            (CREATE_SQ, 0),
            (CREATE_CQ, 0),
            (CREATE_SQ, 0),
            (CREATE_CQ, 0),
            (CREATE_SQ, 0),
        ]
    );
    assert_eq!(&state.host_info[0..4], &5u32.to_le_bytes());
    assert_eq!(&state.host_info[4..15], b"base-kernel");
    assert_eq!(&state.host_info[172..176], &2u32.to_le_bytes());
    assert_eq!(&state.host_info[184..186], &0x0200u16.to_le_bytes());
    assert_eq!((state.events_enabled, state.mtu), (Some(0), Some(1500)));
    // Transmit queues first, each its completion queue first; then receive queues.
    let completions: Vec<_> = state
        .completion_queues
        .iter()
        .map(|queue| (queue.words, queue.depth, queue.vector, queue.interrupts))
        .collect();
    assert_eq!(
        completions,
        [
            (2, 8, 1, true),
            (2, 8, 2, true),
            (4, 8, 1, true),
            (4, 8, 2, true)
        ]
    );
    let submissions: Vec<_> = state
        .submission_queues
        .iter()
        .map(|queue| {
            (
                queue.direction,
                queue.placement,
                queue.completions,
                queue.depth,
            )
        })
        .collect();
    assert_eq!(
        submissions,
        [(1, 1, 0, 8), (1, 1, 1, 8), (2, 1, 2, 8), (2, 1, 3, 8)]
    );
    // Every receive buffer posted.
    assert_eq!(state.submission_queues[2].doorbell, 8);
}

#[test]
fn reads_registers_through_memory_for_a_revision_that_says_so() {
    let model = device(|_| {});
    start(model.clone(), 0, 2, 1).expect("started");
    assert_ne!(model.state().response, 0);
}

#[test]
fn sets_up_transmit_queues_in_the_devices_memory() {
    let model = device(low_latency);
    let ena = started(&model, 2);
    assert!(ena.low_latency);
    assert_eq!(ena.pairs[1].placement().low_latency, Some(8 * 128));
    let state = model.state();
    assert_eq!(state.low_latency_set, Some([1, 1, 2, 1, 3]));
    assert_eq!(
        (
            state.submission_queues[0].placement,
            state.submission_queues[0].address
        ),
        (3, 0)
    );
    assert_eq!(state.submission_queues[2].placement, 1);
}

#[test]
fn uses_host_memory_unless_the_low_latency_queues_suit() {
    let changes: [fn(&mut State); 6] = [
        |state| state.low_latency[0] = 0,
        |state| state.low_latency_supported[0] = 2,
        |state| state.low_latency_supported[1] = 2,
        |state| state.low_latency_supported[2] = 1,
        |state| state.low_latency_supported[3] = 0,
        // The feature, without the device's memory.
        |state| state.device_memory.clear(),
    ];
    for change in changes {
        let model = device(|state| {
            low_latency(state);
            change(state);
        });
        assert!(!started(&model, 1).low_latency);
        assert_eq!(model.state().low_latency_set, None);
    }
}

#[test]
fn takes_the_shallower_of_its_queues_and_its_low_latency_queues() {
    let model = device(|state| {
        low_latency(state);
        state.low_latency[1] = 4;
        state.burst = 256;
    });
    let ena = started(&model, 1);
    assert_eq!((ena.transmit_depth, ena.receive_depth), (4, 8));
    assert_eq!(ena.description.low_latency_burst, 256);
    // A burst limit the device names, without the acceleration that limits it, is none.
    let model = device(|state| {
        low_latency(state);
        state.accelerations = 0x1;
        state.burst = 256;
    });
    let ena = started(&model, 1);
    assert_eq!(ena.description.low_latency_burst, 0);
    assert_eq!(model.state().low_latency_set.unwrap()[4], 0x1);
}

#[test]
fn reads_the_elder_queue_limits_and_sets_only_what_the_device_has() {
    let model = device(|state| state.features = 1 << 1);
    started(&model, 1);
    let state = model.state();
    assert!(state.commands.contains(&(GET_FEATURE, MAX_QUEUES)));
    assert!(!state.commands.contains(&(SET_FEATURE, EVENTS)));
    assert!(!state.commands.contains(&(SET_FEATURE, MTU)));
}

#[test]
fn sends_frames_from_host_memory_round_its_ring() {
    let model = device(|_| {});
    let mut ena = started(&model, 1);
    let pair = &mut ena.pairs[0];
    let transmitter = pair.transmitter();
    assert!(!transmitter.completes_checksums());
    // Past the ring's 8 descriptors, and its phase's flip, more than twice.
    for index in 0..20u8 {
        let sent = frame(100 + usize::from(index), index);
        assert!(pair.transmitter().send(|buffer| {
            assert_eq!(buffer.len(), 2048);
            buffer[..sent.len()].copy_from_slice(&sent);
            Some(sent.len())
        }));
        assert_eq!(model.state().sent.len(), usize::from(index));
        pair.flush();
        assert_eq!(model.state().sent[usize::from(index)].frame, sent);
        assert_eq!(pair.reclaim(), 1);
    }
    // A flush with nothing written rings nothing.
    let before = model.state().submission_queues[0].doorbell;
    pair.flush();
    assert_eq!(model.state().submission_queues[0].doorbell, before);
}

#[test]
fn sends_frames_through_the_devices_memory_inline_and_beyond() {
    let model = device(low_latency);
    let mut ena = started(&model, 1);
    let pair = &mut ena.pairs[0];
    for (index, length) in [60, 96, 97, 1514, 40, 200, 300, 1000, 64, 70]
        .into_iter()
        .enumerate()
    {
        let sent = frame(length, index as u8);
        assert!(pair.transmitter().send(|buffer| {
            buffer[..length].copy_from_slice(&sent);
            Some(length)
        }));
        pair.flush();
        let state = model.state();
        let last = state.sent.last().unwrap();
        assert_eq!(
            (last.frame.as_slice(), last.inline),
            (sent.as_slice(), length.min(96))
        );
        drop(state);
        assert_eq!(pair.reclaim(), 1);
    }
}

#[test]
fn rings_the_doorbell_within_a_burst_the_device_limits() {
    let model = device(|state| {
        low_latency(state);
        state.burst = 256;
    });
    let mut ena = started(&model, 1);
    let pair = &mut ena.pairs[0];
    // Two entries of 128 bytes a burst: the second rings it, unflushed.
    assert!(pair.transmitter().send(|_| Some(60)));
    assert!(model.state().sent.is_empty());
    assert!(pair.transmitter().send(|_| Some(60)));
    assert_eq!(model.state().sent.len(), 2);
    assert!(pair.transmitter().send(|_| Some(60)));
    pair.flush();
    assert_eq!(model.state().sent.len(), 3);
}

#[test]
fn sends_no_more_than_its_ring_holds() {
    let model = device(|state| state.holding = true);
    let mut ena = started(&model, 1);
    let pair = &mut ena.pairs[0];
    // A descriptor's room kept free.
    for _ in 0..7 {
        assert!(pair.transmitter().send(|_| Some(60)));
    }
    assert!(!pair.transmitter().send(|_| Some(60)));
    pair.flush();
    assert_eq!(pair.reclaim(), 0);
    {
        let mut state = model.state();
        // Out of order, then one named twice, and one the queue lacks, which free nothing more.
        for request in [3, 0, 3, 99] {
            state.complete_transmit(0, request);
        }
    }
    assert_eq!(pair.reclaim(), 2);
    // A frame not written takes nothing; one written too long is cut to its buffer.
    assert!(pair.transmitter().send(|_| None));
    assert!(pair.transmitter().send(|_| Some(3000)));
    pair.flush();
    assert_eq!(model.state().sent.last().unwrap().frame.len(), 2048);
}

#[test]
fn sends_no_more_than_its_buffers() {
    let model = device(|state| state.holding = true);
    let mut ena = started(&model, 1);
    let pair = &mut ena.pairs[0];
    for _ in 0..7 {
        assert!(pair.transmitter().send(|_| Some(60)));
    }
    pair.flush();
    // Completions for every slot but buffers returned for none: the ring has room, but no buffer is free.
    {
        let mut state = model.state();
        for _ in 0..7 {
            state.complete_transmit(0, 99);
        }
    }
    assert_eq!(pair.reclaim(), 0);
    assert!(pair.transmitter().send(|_| Some(60)));
    assert!(!pair.transmitter().send(|_| Some(60)));
}

#[test]
fn receives_frames_round_its_ring() {
    let model = device(|_| {});
    let mut ena = started(&model, 1);
    let pair = &mut ena.pairs[0];
    let mut received = Vec::new();
    assert_eq!(
        pair.receive(64, |frame, _| received.push(frame.to_vec())),
        0
    );
    for index in 0..20u8 {
        assert!(
            model
                .state()
                .deliver(1, &frame(64, index), true, true, index % 3)
        );
        assert_eq!(
            pair.receive(64, |frame, _| received.push(frame.to_vec())),
            1
        );
    }
    assert_eq!(
        received,
        (0..20).map(|index| frame(64, index)).collect::<Vec<_>>()
    );
    assert_eq!(model.state().submission_queues[1].doorbell, 28);
}

#[test]
fn receives_no_more_than_its_limit_or_its_buffers() {
    let model = device(|_| {});
    let mut ena = started(&model, 1);
    let pair = &mut ena.pairs[0];
    for index in 0..8 {
        assert!(model.state().deliver(1, &frame(80, index), true, true, 0));
    }
    assert!(!model.state().deliver(1, &frame(80, 8), true, true, 0));
    assert_eq!(pair.receive(3, |_, _| {}), 3);
    assert_eq!(pair.receive(64, |_, _| {}), 5);
    assert!(model.state().deliver(1, &frame(80, 8), true, true, 0));
}

#[test]
fn drops_frames_spanning_buffers_or_naming_none() {
    let model = device(|_| {});
    let mut ena = started(&model, 1);
    let pair = &mut ena.pairs[0];
    {
        let mut state = model.state();
        state.deliver(1, &frame(64, 0), true, false, 0);
        state.deliver(1, &frame(64, 1), false, false, 0);
        state.deliver(1, &frame(64, 2), false, true, 0);
        // Past its buffer, from its offset.
        state.deliver(1, &frame(2000, 3), true, true, 100);
        state.complete_receive(1, 99);
        state.deliver(1, &frame(64, 4), true, true, 0);
    }
    let mut received = Vec::new();
    assert_eq!(
        pair.receive(64, |frame, _| received.push(frame.to_vec())),
        6
    );
    assert_eq!(received, [frame(64, 4)]);
}

#[test]
fn answers_through_the_transmitter_it_is_given() {
    let model = device(|_| {});
    let mut ena = started(&model, 1);
    let pair = &mut ena.pairs[0];
    model.state().deliver(1, &frame(70, 1), true, true, 0);
    pair.receive(64, |frame, mut transmitter| {
        assert!(transmitter.send(|buffer| {
            buffer[..frame.len()].copy_from_slice(frame);
            Some(frame.len())
        }));
    });
    pair.flush();
    assert_eq!(model.state().sent[0].frame, frame(70, 1));
}

#[test]
fn unmasks_interrupts_unless_their_events_are_here() {
    let model = device(|state| state.holding = true);
    let mut ena = started(&model, 1);
    let pair = &mut ena.pairs[0];
    let placement = pair.placement();
    assert!(pair.enable_receive_interrupts());
    assert_eq!(model.state().unmasked, [placement.receive_unmask]);
    pair.disable_receive_interrupts();
    model.state().deliver(1, &frame(64, 0), true, true, 0);
    assert!(!pair.enable_receive_interrupts());
    assert!(pair.enable_transmit_interrupts());
    pair.disable_transmit_interrupts();
    pair.transmitter().send(|_| Some(60));
    pair.flush();
    model.state().complete_transmit(0, 7);
    assert!(!pair.enable_transmit_interrupts());
    assert_eq!(
        model.state().unmasked.last(),
        Some(&placement.transmit_unmask)
    );
}

#[test]
fn wraps_its_admin_queue() {
    // Enough queues for more commands than the admin queue holds: 5 before them, and 4 for each of 8 pairs.
    let model = device(|_| {});
    let ena = start(model.clone(), 1, 9, 8).expect("started");
    assert_eq!(ena.pairs.len(), 8);
    assert_eq!(model.state().made, 37);
}

#[test]
fn needs_msix_entries_and_a_ready_device_that_resets() {
    assert_eq!(
        start(device(|_| {}), 1, 1, 1).err(),
        Some(Error::Unusable(
            "the device has too few MSI-X entries for a queue pair"
        ))
    );
    assert_eq!(
        start(device(|state| state.ready = false), 1, 2, 1).err(),
        Some(Error::Unusable("the device is not ready"))
    );
    assert_eq!(
        start(device(|state| state.capabilities &= !0x3E), 1, 2, 1).err(),
        Some(Error::Unusable("the device gives no time to reset in"))
    );
    for stuck in [false, true] {
        let model = device(|state| state.reset_stuck = Some(stuck));
        assert_eq!(start(model.clone(), 1, 2, 1).err(), Some(Error::Reset));
        // 100 ms of pauses, after what the reset took to start.
        assert!(model.state().pauses >= 10_000);
    }
}

#[test]
fn gives_up_on_a_register_never_answered() {
    // The device's status, its capabilities, its status as it resets, its version and its controller's, each in turn.
    for (answers, register) in [(0, 0x58), (1, 0x08), (2, 0x58), (4, 0x00), (5, 0x04)] {
        let model = device(|state| state.answers = Some(answers));
        assert_eq!(
            start(model.clone(), 0, 2, 1).err(),
            Some(Error::Register(register))
        );
        assert!(model.state().pauses >= 20_000);
    }
}

#[test]
fn refuses_versions_and_widths_it_cannot_use() {
    assert_eq!(
        start(device(|state| state.controller = 0x0100_0000), 1, 2, 1).err(),
        Some(Error::Unusable("the device's controller has no version"))
    );
    for width in [31, 49] {
        let model = device(|state| state.capabilities = (1 << 1) | (width << 8));
        assert_eq!(
            start(model.clone(), 1, 2, 1).err(),
            Some(Error::Unusable(
                "the device reaches memory with addresses of a width out of range"
            ))
        );
        // Reset again, having failed.
        assert_eq!(model.state().resets, 2);
    }
    let model = device(|state| state.capabilities |= 5 << 16);
    started(&model, 1);
}

#[test]
fn fails_with_each_command_the_device_fails_but_its_host_info() {
    let status = 5;
    for command in [
        (GET_FEATURE, DEVICE_ATTRIBUTES),
        (GET_FEATURE, MAX_QUEUES_EXTENDED),
        (SET_FEATURE, EVENTS),
        (GET_FEATURE, LOW_LATENCY),
        (SET_FEATURE, LOW_LATENCY),
        (SET_FEATURE, MTU),
        (CREATE_CQ, 0),
        (CREATE_SQ, 0),
    ] {
        let model = device(|state| {
            low_latency(state);
            state.failures.insert(command, status);
        });
        assert_eq!(
            start(model, 1, 2, 1).err(),
            Some(Error::Failed {
                command: command.0,
                status
            })
        );
    }
    let model = device(|state| {
        state.failures.insert((SET_FEATURE, HOST_INFO), status);
    });
    started(&model, 1);
    let model = device(|state| {
        state.features = 1 << 1;
        state.failures.insert((GET_FEATURE, MAX_QUEUES), status);
    });
    assert!(start(model, 1, 2, 1).is_err());
    // The receive queue's completion queue, and the queue itself, of one pair: the 8th and 9th commands.
    for (made, command) in [(7, CREATE_CQ), (8, CREATE_SQ)] {
        let model = device(|state| state.failing = Some((made, status)));
        assert_eq!(
            start(model, 1, 2, 1).err(),
            Some(Error::Failed { command, status })
        );
    }
}

#[test]
fn gives_up_on_commands_never_finished_or_answered_as_others() {
    let model = device(|state| state.hangs = Some(SET_FEATURE));
    assert_eq!(
        start(model.clone(), 1, 2, 1).err(),
        Some(Error::Timeout(SET_FEATURE))
    );
    assert_eq!(model.state().pauses, 300_000);
    let model = device(|state| state.misanswered = Some(GET_FEATURE));
    assert_eq!(
        start(model, 1, 2, 1).err(),
        Some(Error::Unusable("the device answered another admin command"))
    );
}

#[test]
fn refuses_queues_it_cannot_use() {
    assert_eq!(
        start(device(|state| state.extended_version = 2), 1, 2, 1).err(),
        Some(Error::Unusable(
            "the device describes its queues in a version the driver lacks"
        ))
    );
    assert_eq!(
        start(device(|state| state.limits[0] = 0), 1, 2, 1).err(),
        Some(Error::Unusable("the device has no queues for a queue pair"))
    );
    for depth in [4, 6] {
        assert_eq!(
            start(device(|state| state.limits[depth] = 1), 1, 2, 1).err(),
            Some(Error::Unusable("the device's queues are too shallow"))
        );
    }
}

#[test]
fn refuses_offsets_beyond_their_bars() {
    for (wild, limit) in [
        (Wild::Unmask(0), 0x4000),
        (Wild::Doorbell(0), 0x4000),
        (Wild::Unmask(1), 0x4000),
        (Wild::Doorbell(1), 0x4000),
        (Wild::DeviceMemory, 8 * 8 * 128),
    ] {
        let model = device(|state| {
            low_latency(state);
            state.wild = Some(wild);
        });
        assert_eq!(
            start(model, 1, 2, 1).err(),
            Some(Error::Offset {
                offset: limit,
                limit
            })
        );
    }
}

#[test]
fn fails_wherever_memory_runs_out_and_resets_the_device() {
    let counting = device(|state| state.allocations = Some(usize::MAX));
    start(counting.clone(), 0, 3, 2).expect("started");
    let made = usize::MAX - counting.state().allocations.unwrap();
    for allowed in 0..made {
        let model = device(|state| state.allocations = Some(allowed));
        assert_eq!(start(model.clone(), 0, 3, 2).err(), Some(Error::NoMemory));
        // Once reset, reset again.
        assert_eq!(model.state().resets, if allowed == 0 { 0 } else { 2 });
    }
}

#[test]
fn says_why_it_cannot_be_used() {
    let messages = [
        (Error::NoMemory, "out of memory for the device"),
        (
            Error::Register(0x58),
            "the device did not answer a read of its register 0x58 in time",
        ),
        (Error::Reset, "the device did not reset in time"),
        (
            Error::Timeout(1),
            "the device did not finish CREATE_SQ in time",
        ),
        (
            Error::Timeout(3),
            "the device did not finish CREATE_CQ in time",
        ),
        (
            Error::Timeout(8),
            "the device did not finish GET_FEATURE in time",
        ),
        (
            Error::Failed {
                command: 9,
                status: 5,
            },
            "the device failed SET_FEATURE, with status 5",
        ),
        (
            Error::Timeout(99),
            "the device did not finish an admin command in time",
        ),
        (
            Error::Offset {
                offset: 0x4000,
                limit: 0x4000,
            },
            "the device named offset 0x4000, beyond its BAR's 0x4000 bytes",
        ),
        (Error::Unusable("why"), "why"),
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
