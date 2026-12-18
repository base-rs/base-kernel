// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The serial console (COM1, a 16550 UART): kernel messages, and the standard library's standard output and error; and, received, Ctrl-C, which raises `SIGINT`. Other input is discarded.

use crate::arch::ioapic::{self, Trigger};
use crate::arch::{inb, outb};
use crate::{cpu, interrupt, signal};
use core::fmt::{self, Write};
use spin::Mutex;

const COM1: u16 = 0x3F8;

static LOCK: Mutex<()> = Mutex::new(());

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
    ioapic::route_isa(u16::from(IRQ), ISA, registration.vector, boot.apic_id)?;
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

fn write_byte(byte: u8) {
    while inb(COM1 + 5) & 0x20 == 0 {
        core::hint::spin_loop();
    }
    outb(COM1, byte);
}

/// Write bytes without interleaving with other writers.
pub fn write(bytes: &[u8]) {
    let _guard = LOCK.lock();
    for &byte in bytes {
        write_byte(byte);
    }
}

struct Console;

impl Write for Console {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for &byte in text.as_bytes() {
            write_byte(byte);
        }
        Ok(())
    }
}

pub fn print_fmt(arguments: fmt::Arguments<'_>) {
    let _guard = LOCK.lock();
    let _ = Console.write_fmt(arguments);
}

/// How many times `print_regardless` tries for the console before writing without it.
const REGARDLESS_TRIES: u32 = 1_000_000;

/// Print, waiting a while for other writers, and then writing regardless: for the last words of a machine that stops, which a thread that faulted while writing must not hold back. Without allocating.
pub fn print_regardless(arguments: fmt::Arguments<'_>) {
    let guard = (0..REGARDLESS_TRIES).find_map(|_| {
        let guard = LOCK.try_lock();
        if guard.is_none() {
            core::hint::spin_loop();
        }
        guard
    });
    let _ = Console.write_fmt(arguments);
    drop(guard);
}

/// Print a kernel message to the console.
#[macro_export]
macro_rules! kprintln {
    ($($argument:tt)*) => {
        $crate::console::print_fmt(format_args!("{}\n", format_args!($($argument)*)))
    };
}
