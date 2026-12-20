// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A model of the device, for tests, there being no emulator of ENA: its registers, read directly or through memory, its reset, its admin queue's commands, with their phases and IDs, its features, its I/O queues in host memory or its own, and their completions, as Linux's driver expects of the device, at bus addresses of its own, which it reaches the driver's memory through, so that an address the driver gives the device that is not one is caught.
//!
//! Tests set what it says of itself and how it fails: commands that fail, never finish, or are answered as others; registers that are never answered; a reset that never starts or ends; memory that runs out; offsets named beyond their BARs.

use crate::{
    ADMIN_BASE, ADMIN_CAPABILITIES, ADMIN_COMPLETION_BASE, ADMIN_COMPLETION_CAPABILITIES,
    ADMIN_DOORBELL, CAPABILITIES, CONTROLLER_VERSION, DEVICE_CONTROL, DEVICE_STATUS, EVENTS_BASE,
    EVENTS_CAPABILITIES, EVENTS_HEAD, Hardware, INTERRUPT_MASK, Memory, PAGE, REGISTER_READ,
    REGISTER_RESPONSE, VERSION, admin,
};
use std::alloc::Layout;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::vec::Vec;

/// BAR 0's size, and where the model puts the registers it names: completion queues' interrupt registers, then submission queues' doorbells.
pub const REGISTERS: usize = 0x4000;
pub const UNMASKS: u32 = 0x1000;
pub const DOORBELLS: u32 = 0x2000;

/// What the model names beyond its BARs, instead of what it would.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wild {
    /// A completion queue's interrupt register, of the `n`th completion queue made.
    Unmask(u16),
    /// A submission queue's doorbell, of the `n`th submission queue made.
    Doorbell(u16),
    /// A low-latency queue's entries.
    DeviceMemory,
}

/// A queue the driver created.
#[derive(Clone, Debug, Default)]
pub struct Queue {
    pub direction: u8,
    pub placement: u8,
    pub completions: u16,
    pub depth: u16,
    pub address: u64,
    /// For a completion queue: its entries' words, interrupts asked for, and its MSI-X entry.
    pub words: u8,
    pub interrupts: bool,
    pub vector: u32,
    /// For a submission queue: its descriptors taken, the count its doorbell was last rung with, and the offset of its entries in the device's memory.
    pub taken: u16,
    pub doorbell: u16,
    pub device_memory: usize,
    /// For a completion queue: its entries written.
    pub written: u16,
}

/// A frame the driver sent: its queue, its bytes, and how many inline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub queue: usize,
    pub frame: Vec<u8>,
    pub inline: usize,
}

/// The device's state, and what the driver did to it.
pub struct State {
    // What the device says of itself.
    pub version: u32,
    pub controller: u32,
    pub capabilities: u32,
    pub ready: bool,
    pub features: u32,
    pub mac: [u8; 6],
    pub max_mtu: u32,
    /// The extended queue limits' version, and its limits: transmit submission and completion queues, receive's, and their depths.
    pub extended_version: u8,
    pub limits: [u32; 8],
    /// Low-latency queues: how many, their depth, what layouts the device supports (header location, entry size, descriptors before the header, stride), its accelerations, and its burst limit.
    pub low_latency: [u32; 2],
    pub low_latency_supported: [u16; 4],
    pub accelerations: u16,
    pub burst: u16,
    pub device_memory: Vec<u8>,

    // How it fails.
    /// Commands failed, by opcode, and for features by feature too, with a status.
    pub failures: BTreeMap<(u8, u8), u8>,
    pub hangs: Option<u8>,
    /// A command answered with another's ID.
    pub misanswered: Option<u8>,
    /// How many register reads through memory are answered, if not all.
    pub answers: Option<u32>,
    /// The command, by its number among those made, failed with a status.
    pub failing: Option<(u32, u8)>,
    /// Whether a reset never starts, or never ends.
    pub reset_stuck: Option<bool>,
    pub wild: Option<Wild>,
    pub allocations: Option<usize>,
    /// Whether sent frames are completed, and received buffers completed in reverse.
    pub holding: bool,

    // What the driver did.
    pub response: u64,
    pub resetting: bool,
    pub resets: u32,
    pub admin: [u64; 2],
    pub admin_capabilities: [u32; 2],
    pub events: u64,
    pub events_capabilities: u32,
    pub events_head: u32,
    pub interrupt_mask: u32,
    /// Commands made, and the phase the device expects of the next.
    pub made: u32,
    pub phase: u8,
    pub commands: Vec<(u8, u8)>,
    pub host_info: Vec<u8>,
    pub events_enabled: Option<u32>,
    /// `SET_FEATURE` of low-latency queues: its layout and accelerations.
    pub low_latency_set: Option<[u16; 5]>,
    pub mtu: Option<u32>,
    pub completion_queues: Vec<Queue>,
    pub submission_queues: Vec<Queue>,
    pub unmasked: Vec<usize>,
    pub sent: Vec<Sent>,
    pub pauses: u64,
    regions: Vec<(u64, *mut u8, usize)>,
    next_address: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: 0x0002,
            controller: 0x0001_0000,
            // A reset in 100 ms, addresses of 48 bits, and admin commands in 3 s by default.
            capabilities: (1 << 1) | (48 << 8),
            ready: true,
            features: (1 << 1) | (1 << 7) | (1 << 14) | (1 << 26),
            mac: [0x0a, 0x1b, 0x2c, 0x3d, 0x4e, 0x5f],
            max_mtu: 9216,
            extended_version: 1,
            limits: [8, 8, 8, 8, 8, 8, 8, 8],
            low_latency: [8, 8],
            low_latency_supported: [1, 1, 2, 1],
            accelerations: 0x3,
            burst: 0,
            device_memory: Vec::new(),
            failures: BTreeMap::new(),
            hangs: None,
            misanswered: None,
            answers: None,
            failing: None,
            reset_stuck: None,
            wild: None,
            allocations: None,
            holding: false,
            response: 0,
            resetting: false,
            resets: 0,
            admin: [0; 2],
            admin_capabilities: [0; 2],
            events: 0,
            events_capabilities: 0,
            events_head: 0,
            interrupt_mask: 0,
            made: 0,
            phase: 1,
            commands: Vec::new(),
            host_info: Vec::new(),
            events_enabled: None,
            low_latency_set: None,
            mtu: None,
            completion_queues: Vec::new(),
            submission_queues: Vec::new(),
            unmasked: Vec::new(),
            sent: Vec::new(),
            pauses: 0,
            regions: Vec::new(),
            next_address: 0x1_0000_0000,
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        for &(_, pointer, size) in &self.regions {
            // SAFETY: Allocated in `allocate` with this layout.
            unsafe { std::alloc::dealloc(pointer, Layout::from_size_align(size, PAGE).unwrap()) };
        }
    }
}

impl State {
    /// Where the driver's memory at bus address `address` is, `length` bytes of it, which must be within what was given.
    fn at(&self, address: u64, length: usize) -> *mut u8 {
        let &(base, pointer, _) = self
            .regions
            .iter()
            .find(|&&(base, _, size)| {
                address >= base && address + length as u64 <= base + size as u64
            })
            .expect("the device was given an address that is not memory it reaches");
        // SAFETY: Within the region, as found.
        unsafe { pointer.add((address - base) as usize) }
    }

    pub fn read(&self, address: u64, length: usize) -> Vec<u8> {
        // SAFETY: Within the region, as `at` checks.
        unsafe { std::slice::from_raw_parts(self.at(address, length), length).to_vec() }
    }

    pub fn write(&self, address: u64, bytes: &[u8]) {
        // SAFETY: Within the region, as `at` checks.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.at(address, bytes.len()),
                bytes.len(),
            )
        }
    }

    fn u16(bytes: &[u8], offset: usize) -> u16 {
        u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
    }

    fn u32(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    /// A 48-bit address, as the device takes them.
    fn address(bytes: &[u8], offset: usize) -> u64 {
        u64::from(Self::u32(bytes, offset)) | u64::from(Self::u16(bytes, offset + 4)) << 32
    }

    /// The register at `offset`, as the device would answer it.
    fn register(&self, offset: usize) -> u32 {
        match offset {
            VERSION => self.version,
            CONTROLLER_VERSION => self.controller,
            CAPABILITIES => self.capabilities,
            DEVICE_STATUS => u32::from(self.ready) | if self.resetting { 1 << 3 } else { 0 },
            _ => unreachable!("a register the model lacks: {offset:#x}"),
        }
    }

    /// Run the commands the driver made, up to `made`, answering each in the completion queue.
    fn run_commands(&mut self, made: u32) {
        while self.made != made {
            let slot = u64::from(self.made % 32) * 64;
            let command = self.read(self.admin[0] + slot, 64);
            let identifier = Self::u16(&command, 0);
            assert_eq!(u32::from(identifier), self.made % 32, "the command's ID");
            assert_eq!(command[3] & 1, self.phase, "the command's phase");
            let (opcode, feature) = (command[2], command[17]);
            if self.hangs == Some(opcode) {
                return;
            }
            self.commands.push((opcode, feature));
            let mut answer = [0u8; 64];
            let failing = self.failing.filter(|&(made, _)| made == self.made);
            let status = match self
                .failures
                .get(&(opcode, feature))
                .copied()
                .or(failing.map(|(_, status)| status))
            {
                Some(status) => status,
                None => {
                    self.execute(&command, &mut answer);
                    0
                }
            };
            let answered = if self.misanswered == Some(opcode) {
                identifier ^ 1
            } else {
                identifier
            };
            answer[0..2].copy_from_slice(&answered.to_le_bytes());
            answer[2] = status;
            // The completion's phase, which flips as the completion queue wraps, as the submissions' does.
            answer[3] = self.phase;
            self.write(self.admin[1] + slot, &answer);
            self.made += 1;
            if self.made.is_multiple_of(32) {
                self.phase ^= 1;
            }
        }
    }

    /// Do what `command` asks, answering in `answer`, at its byte 8 for a feature.
    fn execute(&mut self, command: &[u8], answer: &mut [u8; 64]) {
        let put = |answer: &mut [u8; 64], offset: usize, bytes: &[u8]| {
            answer[8 + offset..8 + offset + bytes.len()].copy_from_slice(bytes)
        };
        match (command[2], command[17]) {
            (admin::SET_FEATURE, admin::HOST_INFO) => {
                self.host_info = self.read(Self::address(command, 20), 196);
            }
            (admin::GET_FEATURE, admin::DEVICE_ATTRIBUTES) => {
                put(answer, 8, &self.features.to_le_bytes());
                put(answer, 24, &self.mac);
                put(answer, 32, &self.max_mtu.to_le_bytes());
            }
            (admin::GET_FEATURE, admin::MAX_QUEUES_EXTENDED) => {
                assert_eq!(command[18], 1, "the extended queue limits' version");
                answer[8] = self.extended_version;
                for (index, limit) in self.limits.iter().enumerate() {
                    put(answer, 4 + 4 * index, &limit.to_le_bytes());
                }
            }
            (admin::GET_FEATURE, admin::MAX_QUEUES) => {
                // Submission queues and their depth, then completion queues and theirs.
                for (index, limit) in [
                    self.limits[0],
                    self.limits[4],
                    self.limits[1],
                    self.limits[5],
                ]
                .iter()
                .enumerate()
                {
                    put(answer, 4 * index, &limit.to_le_bytes());
                }
            }
            (admin::SET_FEATURE, admin::EVENTS) => {
                self.events_enabled = Some(Self::u32(command, 24));
            }
            (admin::GET_FEATURE, admin::LOW_LATENCY) => {
                put(answer, 0, &self.low_latency[0].to_le_bytes());
                put(answer, 4, &self.low_latency[1].to_le_bytes());
                for (index, supported) in self.low_latency_supported.iter().enumerate() {
                    put(answer, 8 + 4 * index, &supported.to_le_bytes());
                }
                put(answer, 28, &self.accelerations.to_le_bytes());
                put(answer, 30, &self.burst.to_le_bytes());
            }
            (admin::SET_FEATURE, admin::LOW_LATENCY) => {
                self.low_latency_set =
                    Some([30, 34, 38, 42, 48].map(|offset| Self::u16(command, offset)));
            }
            (admin::SET_FEATURE, admin::MTU) => self.mtu = Some(Self::u32(command, 20)),
            (admin::CREATE_CQ, _) => {
                let index = self.completion_queues.len() as u16;
                let queue = Queue {
                    interrupts: command[4] & (1 << 5) != 0,
                    words: command[5],
                    depth: Self::u16(command, 6),
                    vector: Self::u32(command, 8),
                    address: Self::address(command, 12),
                    ..Queue::default()
                };
                self.at(
                    queue.address,
                    usize::from(queue.depth) * usize::from(queue.words) * 4,
                );
                let unmask = if self.wild == Some(Wild::Unmask(index)) {
                    REGISTERS as u32
                } else {
                    UNMASKS + u32::from(index) * 4
                };
                answer[8..10].copy_from_slice(&index.to_le_bytes());
                answer[20..24].copy_from_slice(&unmask.to_le_bytes());
                self.completion_queues.push(queue);
            }
            (admin::CREATE_SQ, _) => {
                let index = self.submission_queues.len() as u16;
                let mut queue = Queue {
                    direction: command[4] >> 5,
                    placement: command[6] & 0xF,
                    completions: Self::u16(command, 8),
                    depth: Self::u16(command, 10),
                    address: Self::address(command, 12),
                    ..Queue::default()
                };
                assert_eq!(command[7], 1, "physically contiguous");
                if queue.placement == admin::HOST_MEMORY {
                    self.at(queue.address, usize::from(queue.depth) * 16);
                } else {
                    assert_eq!(queue.address, 0, "a low-latency queue's address left empty");
                    queue.device_memory = if self.wild == Some(Wild::DeviceMemory) {
                        self.device_memory.len()
                    } else {
                        usize::from(index) * usize::from(queue.depth) * 128
                    };
                }
                let doorbell = if self.wild == Some(Wild::Doorbell(index)) {
                    REGISTERS as u32
                } else {
                    DOORBELLS + u32::from(index) * 4
                };
                answer[8..10].copy_from_slice(&index.to_le_bytes());
                answer[12..16].copy_from_slice(&doorbell.to_le_bytes());
                answer[16..20].copy_from_slice(&(queue.device_memory as u32).to_le_bytes());
                self.submission_queues.push(queue);
            }
            _ => unreachable!("an admin command the model lacks"),
        }
    }

    /// Write completion queue `queue`'s next entry, `entry`, with its phase at `phase_bit`.
    fn complete(&mut self, queue: usize, mut entry: Vec<u8>, phase_bit: u32) {
        let completions = &self.completion_queues[queue];
        let size = usize::from(completions.words) * 4;
        let written = completions.written;
        let phase = u32::from((written / completions.depth).is_multiple_of(2));
        let mut word = Self::u32(&entry, (phase_bit / 32) as usize * 4);
        word |= phase << (phase_bit % 32);
        let at = (phase_bit / 32) as usize * 4;
        entry[at..at + 4].copy_from_slice(&word.to_le_bytes());
        let address = completions.address + u64::from(written % completions.depth) * size as u64;
        self.write(address, &entry);
        self.completion_queues[queue].written += 1;
    }

    /// Send what transmit queue `queue`'s descriptors hold, up to `count`, completing each unless holding.
    fn send(&mut self, queue: usize, count: u16) {
        while self.submission_queues[queue].taken != count {
            let submissions = self.submission_queues[queue].clone();
            let slot = usize::from(submissions.taken % submissions.depth);
            let pass = u32::from((submissions.taken / submissions.depth).is_multiple_of(2));
            let (descriptor, frame, inline) = if submissions.placement == admin::HOST_MEMORY {
                let descriptor = self.read(submissions.address + slot as u64 * 16, 16);
                let word = Self::u32(&descriptor, 0);
                assert_eq!(word & (1 << 26), 1 << 26, "the frame's first");
                (descriptor, Vec::new(), 0)
            } else {
                let entry = submissions.device_memory + slot * 128;
                let bytes = self.device_memory[entry..entry + 128].to_vec();
                let meta = Self::u32(&bytes, 0);
                assert_eq!(meta & (1 << 23), 1 << 23, "a meta descriptor first");
                assert_eq!((meta >> 24) & 1, pass, "the meta descriptor's phase");
                let descriptor = bytes[16..32].to_vec();
                let inline = (Self::u32(&descriptor, 12) >> 24) as usize;
                (descriptor, bytes[32..32 + inline].to_vec(), inline)
            };
            let word = Self::u32(&descriptor, 0);
            assert_eq!((word >> 24) & 1, pass, "the descriptor's phase");
            assert_eq!(
                word & (3 << 27),
                3 << 27,
                "the frame's last, its completion asked for"
            );
            let length = (word & 0xFFFF) as usize;
            let mut frame = frame;
            if length > 0 {
                let address = u64::from(Self::u32(&descriptor, 8))
                    | u64::from(Self::u16(&descriptor, 12)) << 32;
                frame.extend(self.read(address, length));
            }
            let request = ((word >> 16) & 0x3F) << 10 | Self::u32(&descriptor, 4) >> 22;
            self.sent.push(Sent {
                queue,
                frame,
                inline,
            });
            self.submission_queues[queue].taken += 1;
            if !self.holding {
                self.complete_transmit(queue, request as u16);
            }
        }
    }

    /// Complete the frame of request `request` on transmit queue `queue`.
    pub fn complete_transmit(&mut self, queue: usize, request: u16) {
        let completions = usize::from(self.submission_queues[queue].completions);
        let mut entry = std::vec![0u8; 8];
        entry[0..2].copy_from_slice(&request.to_le_bytes());
        self.complete(completions, entry, 24);
    }

    /// Deliver `frame` to receive queue `queue`'s next posted buffer, as the first and last of a frame as given, at `offset` into the buffer; `false` if none is posted.
    pub fn deliver(
        &mut self,
        queue: usize,
        frame: &[u8],
        first: bool,
        last: bool,
        offset: u8,
    ) -> bool {
        let submissions = self.submission_queues[queue].clone();
        if submissions.taken == submissions.doorbell {
            return false;
        }
        let slot = u64::from(submissions.taken % submissions.depth);
        let descriptor = self.read(submissions.address + slot * 16, 16);
        assert_eq!(
            descriptor[3] & 0x1C,
            0x1C,
            "a buffer that is a frame's first and last"
        );
        assert_eq!(
            u16::from(descriptor[3] & 1),
            u16::from((submissions.taken / submissions.depth).is_multiple_of(2)),
            "the descriptor's phase"
        );
        let request = Self::u16(&descriptor, 4);
        let address =
            u64::from(Self::u32(&descriptor, 8)) | u64::from(Self::u16(&descriptor, 12)) << 32;
        self.write(address + u64::from(offset), frame);
        let mut entry = std::vec![0u8; 16];
        let status = u32::from(first) << 26 | u32::from(last) << 27;
        entry[0..4].copy_from_slice(&status.to_le_bytes());
        entry[4..6].copy_from_slice(&(frame.len() as u16).to_le_bytes());
        entry[6..8].copy_from_slice(&request.to_le_bytes());
        entry[14] = offset;
        self.submission_queues[queue].taken += 1;
        self.complete(usize::from(submissions.completions), entry, 24);
        true
    }

    /// Write a receive completion on queue `queue` naming buffer `request`, which may be none it posted.
    pub fn complete_receive(&mut self, queue: usize, request: u16) {
        let completions = usize::from(self.submission_queues[queue].completions);
        let mut entry = std::vec![0u8; 16];
        entry[0..4].copy_from_slice(&(3u32 << 26).to_le_bytes());
        entry[4..6].copy_from_slice(&60u16.to_le_bytes());
        entry[6..8].copy_from_slice(&request.to_le_bytes());
        self.complete(completions, entry, 24);
    }
}

/// The model, as the driver's `Hardware`.
#[derive(Clone, Default)]
pub struct Model(pub Rc<RefCell<State>>);

impl Model {
    pub fn state(&self) -> std::cell::RefMut<'_, State> {
        self.0.borrow_mut()
    }
}

impl Hardware for Model {
    fn read32(&self, offset: usize) -> u32 {
        self.0.borrow().register(offset).to_le()
    }

    fn write32(&self, offset: usize, value: u32) {
        let mut state = self.0.borrow_mut();
        let value = u32::from_le(value);
        let high = |old: u64| old & 0xFFFF_FFFF | u64::from(value) << 32;
        let low = |old: u64| old & !0xFFFF_FFFF | u64::from(value);
        match offset {
            REGISTER_RESPONSE => state.response = low(state.response),
            0x64 => state.response = high(state.response),
            REGISTER_READ => {
                let register = (value >> 16) as usize;
                // Answered at the address given since the last reset, if one was, while answers last.
                let answered = state.answers.is_none_or(|answers| answers > 0);
                if let Some(answers) = &mut state.answers {
                    *answers = answers.saturating_sub(1);
                }
                if answered && state.response != 0 {
                    let mut answer = std::vec![0u8; 8];
                    answer[0..2].copy_from_slice(&(value as u16).to_le_bytes());
                    answer[2..4].copy_from_slice(&(register as u16).to_le_bytes());
                    answer[4..8].copy_from_slice(&state.register(register).to_le_bytes());
                    state.write(state.response, &answer);
                }
            }
            DEVICE_CONTROL if value & 1 != 0 => {
                state.resets += 1;
                state.response = 0;
                state.resetting = state.reset_stuck != Some(false);
            }
            DEVICE_CONTROL => state.resetting = state.reset_stuck == Some(true),
            ADMIN_BASE => state.admin[0] = low(state.admin[0]),
            0x14 => state.admin[0] = high(state.admin[0]),
            ADMIN_COMPLETION_BASE => state.admin[1] = low(state.admin[1]),
            0x24 => state.admin[1] = high(state.admin[1]),
            ADMIN_CAPABILITIES => state.admin_capabilities[0] = value,
            ADMIN_COMPLETION_CAPABILITIES => state.admin_capabilities[1] = value,
            EVENTS_BASE => state.events = low(state.events),
            0x3C => state.events = high(state.events),
            EVENTS_CAPABILITIES => state.events_capabilities = value,
            EVENTS_HEAD => state.events_head = value,
            INTERRUPT_MASK => state.interrupt_mask = value,
            ADMIN_DOORBELL => state.run_commands(value),
            offset if offset >= DOORBELLS as usize => {
                let queue = (offset - DOORBELLS as usize) / 4;
                state.submission_queues[queue].doorbell = value as u16;
                if state.submission_queues[queue].direction == admin::TRANSMIT {
                    state.send(queue, value as u16);
                }
            }
            offset if offset >= UNMASKS as usize => {
                assert_eq!(value, 1 << 30, "unmasked, without moderation");
                state.unmasked.push(offset);
            }
            _ => unreachable!("a register the model lacks: {offset:#x}"),
        }
    }

    fn registers(&self) -> usize {
        REGISTERS
    }

    fn device_memory(&self) -> usize {
        self.0.borrow().device_memory.len()
    }

    fn push(&self, offset: usize, entry: &[u8; 128]) {
        self.0.borrow_mut().device_memory[offset..offset + 128].copy_from_slice(entry);
    }

    fn allocate(&self, size: usize) -> Option<Memory> {
        let mut state = self.0.borrow_mut();
        if let Some(allocations) = &mut state.allocations {
            if *allocations == 0 {
                return None;
            }
            *allocations -= 1;
        }
        assert!(
            size > 0 && size.is_multiple_of(PAGE),
            "memory in whole pages: {size}"
        );
        // SAFETY: A layout of whole pages.
        let pointer =
            unsafe { std::alloc::alloc_zeroed(Layout::from_size_align(size, PAGE).unwrap()) };
        let address = state.next_address;
        // A page apart, so that running off one region is caught.
        state.next_address += (size + PAGE) as u64;
        state.regions.push((address, pointer, size));
        // SAFETY: Allocated, and freed only when the model is.
        Some(unsafe { Memory::new(pointer, address, size) })
    }

    fn pause(&self) {
        self.0.borrow_mut().pauses += 1;
    }
}
