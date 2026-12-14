// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The serial console (COM1, a 16550 UART): kernel messages, and the standard library's standard output and error.

use crate::arch::{inb, outb};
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

/// Print a kernel message to the console.
#[macro_export]
macro_rules! kprintln {
    ($($argument:tt)*) => {
        $crate::console::print_fmt(format_args!("{}\n", format_args!($($argument)*)))
    };
}
