// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The serial console on x86_64: COM1, a 16550 UART, through its I/O ports.

use super::ioapic::{self, Trigger};
use super::{inb, outb};
use crate::{cpu, interrupt, signal};

const COM1: u16 = 0x3F8;

/// Which CPU is running, nonzero before the CPU table is set up too, for the console's lock: through the GS base's MSR, since `rdgsbase` faults until the CPU has enabled it, which comes after the first messages.
pub fn this_cpu() -> u64 {
    const IA32_GS_BASE: u32 = 0xC000_0101;
    super::rdmsr(IA32_GS_BASE).wrapping_add(1)
}

/// Configure COM1 for 115200 baud, 8 data bits, no parity, one stop bit.
pub fn init() {
    outb(COM1 + 1, 0x00); // no interrupts
    outb(COM1 + 3, 0x80); // divisor latch
    outb(COM1, 0x01); // 115200 baud
    outb(COM1 + 1, 0x00);
    outb(COM1 + 3, 0x03); // 8N1
    outb(COM1 + 2, 0xC7); // FIFOs on, cleared
    outb(COM1 + 4, 0x03); // DTR, RTS
}

/// COM1's ISA IRQ, edge triggered and active high by convention.
const IRQ: u8 = 4;
const ISA: Trigger = Trigger {
    level: false,
    active_low: false,
};
/// Ctrl-C.
const INTERRUPT: u8 = 0x03;

/// Interrupt on received bytes, on the boot CPU, so that Ctrl-C raises `SIGINT`. Called on the boot CPU, once its interrupts are set up.
pub fn enable_input() -> Result<(), &'static str> {
    let boot = &cpu::all()[0];
    let registration = interrupt::register_handler(boot.index, receive)
        .ok_or("no interrupt vector for the serial console")?;
    ioapic::route_isa(u16::from(IRQ), ISA, registration.vector, boot.hardware_id)?;
    // Kept for the machine's life.
    core::mem::forget(registration);
    // Discard what arrived before, then interrupt on data (the IER's bit 0), with OUT2, which gates the UART's interrupt line.
    while inb(COM1 + 5) & 1 != 0 {
        inb(COM1);
    }
    outb(COM1 + 4, 0x0B);
    outb(COM1 + 1, 0x01);
    Ok(())
}

/// Take what the console received: Ctrl-C raises `SIGINT`.
fn receive() {
    while inb(COM1 + 5) & 1 != 0 {
        if inb(COM1) == INTERRUPT {
            signal::raise(signal::SIGINT);
        }
    }
}

pub fn write_byte(byte: u8) {
    while inb(COM1 + 5) & 0x20 == 0 {
        core::hint::spin_loop();
    }
    outb(COM1, byte);
}
