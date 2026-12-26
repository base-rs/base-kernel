// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The serial console on aarch64: the UART the device tree names for its standard output, or its first, or, booted through UEFI, the one ACPI's SPCR names (`set_up`), at its memory-mapped registers: an Arm PL011, as QEMU's `virt` machine and Cloud Hypervisor have, or a subset of one, as SBSA's generic UART is, or a 16550, as Firecracker has, its registers `register_shift` apart and `register_width` wide. Until one is set up, the first 8 KiB written are kept, and written once it is, as ACPI's tables are read only once the identity map is made; on a machine without one, what is written is dropped. Its input interrupts the boot CPU, through the GIC's distributor, the UART's interrupt as the device tree or SPCR names it, so that Ctrl-C raises `SIGINT` (`enable_input`).

use crate::{cpu, interrupt, signal};
use base_kernel_devicetree::{DeviceTree, InterruptKind, Trigger, UartKind};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};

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

/// The UART's interrupt, the GIC's INTID, as the device tree or SPCR names it, or 0 for none; and whether it is level-triggered.
static INTERRUPT: AtomicU32 = AtomicU32::new(0);
static LEVEL: AtomicBool = AtomicBool::new(true);

/// Ctrl-C.
const CONTROL_C: u8 = 0x03;

// The PL011's registers: data, flags, line control, control, interrupt mask and interrupt clear, the last two SBSA's generic UART's too; the flags' receive FIFO empty and transmit FIFO full; and the interrupts on received data and on its timeout, which a byte too few to reach the FIFO's level raises.
const PL011_DATA: usize = 0x00;
const PL011_FLAGS: usize = 0x18;
const PL011_LINE_CONTROL: usize = 0x2C;
const PL011_CONTROL: usize = 0x30;
const PL011_INTERRUPT_MASK: usize = 0x38;
const PL011_INTERRUPT_CLEAR: usize = 0x44;
const PL011_RECEIVE_EMPTY: u32 = 1 << 4;
const PL011_TRANSMIT_FULL: u32 = 1 << 5;
const PL011_RECEIVED: u32 = (1 << 4) | (1 << 6);

// The 16550's registers, as numbered before spacing: data, interrupt enable, FIFO control, line control, modem control and line status; the line status's data ready and transmitter empty.
const NS16550_DATA: usize = 0;
const NS16550_INTERRUPTS: usize = 1;
const NS16550_FIFO: usize = 2;
const NS16550_LINE_CONTROL: usize = 3;
const NS16550_MODEM_CONTROL: usize = 4;
const NS16550_LINE_STATUS: usize = 5;
const NS16550_DATA_READY: u8 = 0x01;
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
    // Its interrupt, if a shared peripheral one, which the distributor routes.
    let interrupt = uart
        .interrupt
        .filter(|interrupt| interrupt.kind == InterruptKind::Spi)
        .map(|interrupt| (interrupt.id(), interrupt.trigger == Trigger::Level));
    // SAFETY: The device tree names the UART's registers there, which the boot tables map as device memory.
    unsafe { set_up(kind, uart.region.address as usize, interrupt) };
}

/// Set up the UART of kind `uart` at `base` as the console, its input to interrupt as `interrupt`, its INTID and whether it is level-triggered, says, if it says (`enable_input`), and write what was written before it.
///
/// # Safety
/// `base` must be the UART's registers, mapped as device memory; on the boot CPU alone, before any other runs.
pub unsafe fn set_up(uart: Uart, base: usize, interrupt: Option<(u32, bool)>) {
    if let Some((id, level)) = interrupt {
        INTERRUPT.store(id, Ordering::Relaxed);
        LEVEL.store(level, Ordering::Relaxed);
    }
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

/// Interrupt on received bytes, on the boot CPU, so that Ctrl-C raises `SIGINT`: the UART's interrupt routed through the distributor to a handler's slot, what arrived before discarded, and its receive interrupts enabled. Called on the boot CPU, once its interrupts are set up.
pub fn enable_input() -> Result<(), &'static str> {
    if BASE.load(Ordering::Relaxed) == 0 {
        return Err("no console UART");
    }
    let id = INTERRUPT.load(Ordering::Relaxed);
    if id == 0 {
        return Err("the firmware names no shared interrupt for the console's UART");
    }
    let boot = &cpu::all()[0];
    let registration = interrupt::register_handler(boot.index, receive)
        .ok_or("no interrupt vector for the serial console")?;
    super::gic::route_spi(
        id,
        LEVEL.load(Ordering::Relaxed),
        registration.hardware_id,
        registration.slot(),
    )?;
    // Kept for the machine's life.
    core::mem::forget(registration);
    let pl011 = KIND.load(Ordering::Relaxed) == PL011;
    let base = BASE.load(Ordering::Relaxed);
    if pl011 {
        // SAFETY: The PL011's registers, which `set_up` found: what its receive interrupts recorded before, cleared before the drain, so that a byte arriving after the drain's last look raises one anew.
        unsafe { super::write32(base + PL011_INTERRUPT_CLEAR, PL011_RECEIVED) };
    }
    drain(false);
    if pl011 {
        // SAFETY: As above: its receive interrupts unmasked.
        unsafe { super::write32(base + PL011_INTERRUPT_MASK, PL011_RECEIVED) };
    } else {
        // Data available (the IER's bit 0), with OUT2, which gates a PC's UART's interrupt line, set too.
        write_register(NS16550_MODEM_CONTROL, 0x0B);
        write_register(NS16550_INTERRUPTS, 0x01);
    }
    Ok(())
}

/// Read what the console received, until its FIFO is empty, which lowers its receive interrupts, as reading a PL011's FIFO empty clears them: if `raising`, Ctrl-C raises `SIGINT`; otherwise it is discarded, as what arrived before input was taken is. A PL011's are not cleared after, as Linux's driver leaves them too, since a byte arriving after the last look would have its interrupt cleared with them, and, in QEMU's PL011, which interrupts only as its FIFO reaches its level, never interrupt again.
fn drain(raising: bool) {
    let base = BASE.load(Ordering::Relaxed);
    if KIND.load(Ordering::Relaxed) == PL011 {
        // SAFETY: The PL011's registers, which `set_up` found.
        unsafe {
            while super::read32(base + PL011_FLAGS) & PL011_RECEIVE_EMPTY == 0 {
                if super::read32(base + PL011_DATA) as u8 == CONTROL_C && raising {
                    signal::raise(signal::SIGINT);
                }
            }
        }
    } else {
        while read_register(NS16550_LINE_STATUS) & NS16550_DATA_READY != 0 {
            if read_register(NS16550_DATA) == CONTROL_C && raising {
                signal::raise(signal::SIGINT);
            }
        }
    }
}

/// Take what the console received, in the boot CPU's idle loop, before its interrupt is deactivated: Ctrl-C raises `SIGINT`.
fn receive() {
    drain(true);
}
