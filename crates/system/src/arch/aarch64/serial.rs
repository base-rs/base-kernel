// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The serial console on aarch64: the UART the device tree names for its standard output, or its first, or, booted through UEFI, the one ACPI's SPCR names (`set_up`), at its memory-mapped registers: an Arm PL011, as QEMU's `virt` machine and Cloud Hypervisor have, or a subset of one, as SBSA's generic UART is, or a 16550, as Firecracker has, its registers `register_shift` apart and `register_width` wide. Until one is set up, the first 8 KiB written are kept, and written once it is, as ACPI's tables are read only once the identity map is made; on a machine without one, what is written is dropped.

use base_kernel_devicetree::{DeviceTree, UartKind};
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

/// A console UART's kind.
#[derive(Clone, Copy, Debug)]
pub enum Uart {
    /// An Arm PL011, or a subset of one, as SBSA's generic UART is, which has no line or control registers to set: whether it has them.
    Pl011 { configurable: bool },
    /// A 16550, its registers `1 << shift` bytes apart, and 4 bytes wide if `words`.
    Ns16550 { shift: u8, words: bool },
}

/// What is written before a UART is set up, to be written once one is; and how much.
const EARLY_SIZE: usize = 8 << 10;
static EARLY: [AtomicU8; EARLY_SIZE] = [const { AtomicU8::new(0) }; EARLY_SIZE];
static EARLY_LENGTH: AtomicUsize = AtomicUsize::new(0);

/// The UART's registers; 0 before `init`, or without one.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// Which kind it is (`PL011`, `NS16550`, `NS16550_WORDS`), and a 16550's registers' spacing, as a shift.
static KIND: AtomicU8 = AtomicU8::new(0);
static SHIFT: AtomicU8 = AtomicU8::new(0);

const PL011: u8 = 1;
/// A 16550 whose registers are bytes; and one whose registers are 32-bit words.
const NS16550: u8 = 2;
const NS16550_WORDS: u8 = 3;

// The PL011's registers: data, flags, line control and control; the flags' transmit FIFO full.
const PL011_DATA: usize = 0x00;
const PL011_FLAGS: usize = 0x18;
const PL011_LINE_CONTROL: usize = 0x2C;
const PL011_CONTROL: usize = 0x30;
const PL011_TRANSMIT_FULL: u32 = 1 << 5;

// The 16550's registers, as numbered before spacing: data, interrupt enable, FIFO control, line control, modem control and line status; the line status's transmitter empty.
const NS16550_DATA: usize = 0;
const NS16550_INTERRUPTS: usize = 1;
const NS16550_FIFO: usize = 2;
const NS16550_LINE_CONTROL: usize = 3;
const NS16550_MODEM_CONTROL: usize = 4;
const NS16550_LINE_STATUS: usize = 5;
const NS16550_TRANSMIT_EMPTY: u8 = 0x20;

/// Which CPU is running, nonzero before the CPU table is set up too, for the console's lock: `TPIDR_EL1`, which the boot code clears and `cpu::enter` sets, plus one.
pub fn this_cpu() -> u64 {
    super::cpu_base().wrapping_add(1)
}

/// Find the console in the device tree the boot code received, and set it up: a PL011 enabled to transmit and receive 8-bit characters through its FIFOs; a 16550 for 8N1, its FIFOs on. The baud rate is left as the firmware or monitor set it, as the UART's clock is not known here.
pub fn init() {
    // The device tree is parsed into vectors, before the heap has RAM.
    crate::memory::claim_boot_arena();
    let address = super::setup::BOOT_DEVICE_TREE.load(Ordering::Relaxed) as usize;
    // SAFETY: The boot code stored the device tree's address, which it maps as normal memory, as `memory::init` does.
    let Ok(tree) = (unsafe { DeviceTree::from_address(address) }) else {
        return;
    };
    let Some(uart) = tree.console() else {
        return;
    };
    let kind = match uart.kind {
        UartKind::Pl011 => Uart::Pl011 { configurable: true },
        UartKind::Ns16550 {
            register_shift,
            register_width,
        } => Uart::Ns16550 {
            shift: register_shift as u8,
            words: register_width == 4,
        },
    };
    // SAFETY: The device tree names the UART's registers there, which the boot tables map as device memory.
    unsafe { set_up(kind, uart.region.address as usize) };
}

/// Set up the UART of kind `uart` at `base` as the console, and write what was written before it.
///
/// # Safety
/// `base` must be the UART's registers, mapped as device memory; on the boot CPU alone, before any other runs.
pub unsafe fn set_up(uart: Uart, base: usize) {
    match uart {
        Uart::Pl011 { configurable } => {
            if configurable {
                // SAFETY: Upheld by the caller: 8-bit characters through the FIFOs, and the UART, its transmitter and receiver enabled.
                unsafe {
                    super::write32(base + PL011_LINE_CONTROL, 0x70);
                    super::write32(base + PL011_CONTROL, 0x301);
                }
            }
            KIND.store(PL011, Ordering::Relaxed);
        }
        Uart::Ns16550 { shift, words } => {
            SHIFT.store(shift, Ordering::Relaxed);
            KIND.store(
                if words { NS16550_WORDS } else { NS16550 },
                Ordering::Relaxed,
            );
            BASE.store(base, Ordering::Relaxed);
            write_register(NS16550_INTERRUPTS, 0x00);
            write_register(NS16550_LINE_CONTROL, 0x03);
            write_register(NS16550_FIFO, 0xC7);
            write_register(NS16550_MODEM_CONTROL, 0x03);
        }
    }
    BASE.store(base, Ordering::Relaxed);
    let early = EARLY_LENGTH.swap(0, Ordering::Relaxed);
    for byte in &EARLY[..early] {
        write_byte(byte.load(Ordering::Relaxed));
    }
}

/// A 16550's register `index`, spaced and as wide as the device tree says.
fn register(index: usize) -> usize {
    BASE.load(Ordering::Relaxed) + (index << SHIFT.load(Ordering::Relaxed))
}

fn read_register(index: usize) -> u8 {
    // SAFETY: A 16550's register, which `init` found.
    unsafe {
        if KIND.load(Ordering::Relaxed) == NS16550_WORDS {
            super::read32(register(index)) as u8
        } else {
            super::read8(register(index))
        }
    }
}

fn write_register(index: usize, value: u8) {
    // SAFETY: As for `read_register`.
    unsafe {
        if KIND.load(Ordering::Relaxed) == NS16550_WORDS {
            super::write32(register(index), u32::from(value));
        } else {
            super::write8(register(index), value);
        }
    }
}

pub fn write_byte(byte: u8) {
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 {
        // Kept for the UART yet to be set up, by the writer holding the console.
        let at = EARLY_LENGTH.load(Ordering::Relaxed);
        if at < EARLY_SIZE {
            EARLY[at].store(byte, Ordering::Relaxed);
            EARLY_LENGTH.store(at + 1, Ordering::Relaxed);
        }
        return;
    }
    if KIND.load(Ordering::Relaxed) == PL011 {
        // SAFETY: The PL011's registers, which `init` found.
        unsafe {
            while super::read32(base + PL011_FLAGS) & PL011_TRANSMIT_FULL != 0 {
                core::hint::spin_loop();
            }
            super::write32(base + PL011_DATA, u32::from(byte));
        }
    } else {
        while read_register(NS16550_LINE_STATUS) & NS16550_TRANSMIT_EMPTY == 0 {
            core::hint::spin_loop();
        }
        write_register(NS16550_DATA, byte);
    }
}

/// Ctrl-C from the console needs its UART's interrupt routed through the GIC's distributor, which is still to come on aarch64.
pub fn enable_input() -> Result<(), &'static str> {
    Err("console input is not yet taken on aarch64")
}
