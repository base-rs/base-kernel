// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! ACPI power management with fixed hardware: the power button, which raises `SIGTERM`, and soft-off (S5), which `exit` enters, so that the machine stops when the program does.
//!
//! The FADT names the PM1 registers and the SCI's interrupt; the DSDT's `\_S5` package, the sleep types that soft-off writes. With hardware-reduced ACPI, as Cloud Hypervisor's, soft-off writes the sleep type to the FADT's sleep control register instead; its power button, a device that AML methods drive, is not supported, and does nothing.

use crate::acpi::{self, Fadt};
use crate::arch::ioapic::{self, Trigger};
use crate::arch::{inw, outb, outw};
use crate::{cpu, interrupt, kprintln, signal, time};
use spin::Once;

/// In PM1 status and enable: the power button; and in status, waking, and every fixed event's status, as ACPICA clears them (timer, bus master, global lock, power and sleep buttons, RTC, PCI Express wake, waking).
const POWER_BUTTON: u16 = 1 << 8;
const WAKE: u16 = 1 << 15;
const ALL_STATUS: u16 = 0xC731;
/// In PM1 control: SCI enabled (ACPI mode), the sleep type's position, and sleep enable.
const SCI_ENABLED: u16 = 1 << 0;
const SLEEP_TYPE_SHIFT: u16 = 10;
const SLEEP_TYPE_MASK: u16 = 7 << SLEEP_TYPE_SHIFT;
const SLEEP_ENABLE: u16 = 1 << 13;
/// How long the firmware may take to enter ACPI mode.
const ENABLE_WAIT: u64 = 1_000_000_000;
/// The SCI's convention: level triggered, active low.
const SCI: Trigger = Trigger {
    level: true,
    active_low: true,
};

struct Power {
    fadt: Fadt,
    soft_off: Option<(u8, u8)>,
}

static POWER: Once<Option<Power>> = Once::new();

/// Read the FADT, enter ACPI mode, and have the power button raise `SIGTERM`, through the SCI, on the boot CPU. Called on the boot CPU, once its interrupts are set up.
pub fn init() {
    let power = POWER.call_once(|| {
        let fadt = acpi::fadt()?;
        Some(Power {
            fadt,
            soft_off: acpi::soft_off(fadt.dsdt),
        })
    });
    let Some(Power { fadt, soft_off }) = power else {
        kprintln!("base-kernel: power: no ACPI power management; the power button does nothing");
        return;
    };
    if let Some((a, b)) = soft_off {
        kprintln!(
            "base-kernel: power: soft-off writes \\_S5's sleep type {a} to PM1a's control block {:#x}{}{}",
            fadt.pm1a_control,
            if fadt.pm1b_control != 0 {
                alloc::format!(", and {b} to PM1b's {:#x}", fadt.pm1b_control)
            } else {
                alloc::string::String::new()
            },
            if fadt.sleep_control.is_some() {
                ", or hardware-reduced ACPI's sleep control"
            } else {
                ""
            }
        );
    }
    if soft_off.is_none() {
        kprintln!(
            "base-kernel: power: no \\_S5 in the DSDT or an SSDT, of tables {}; exiting resets the machine, which a cloud may start again",
            acpi::signatures()
        );
    }
    if fadt.sleep_control.is_some() {
        kprintln!("base-kernel: power: hardware-reduced ACPI; the power button does nothing");
        return;
    }
    if inw(fadt.pm1a_control) & SCI_ENABLED == 0 && fadt.smi_command != 0 && fadt.acpi_enable != 0 {
        outb(fadt.smi_command, fadt.acpi_enable);
        let deadline = time::monotonic_nanoseconds() + ENABLE_WAIT;
        while inw(fadt.pm1a_control) & SCI_ENABLED == 0 && time::monotonic_nanoseconds() < deadline
        {
            core::hint::spin_loop();
        }
    }
    if !fadt.fixed_power_button {
        kprintln!(
            "base-kernel: power: the power button is not the fixed-feature one; it does nothing"
        );
        return;
    }
    // Only the power button may raise the SCI: other PM1 events and general-purpose events, which the firmware may have left enabled and the kernel does not handle, are disabled and cleared, so that none holds the level-triggered SCI asserted.
    for event in blocks(fadt) {
        outw(event + u16::from(fadt.pm1_event_length / 2), 0);
        outw(event, ALL_STATUS);
    }
    for (block, length) in [(fadt.gpe0, fadt.gpe0_length), (fadt.gpe1, fadt.gpe1_length)] {
        if block != 0 {
            let half = u16::from(length / 2);
            for offset in 0..half {
                outb(block + half + offset, 0);
                outb(block + offset, u8::MAX);
            }
        }
    }
    let boot = &cpu::all()[0];
    let Some(registration) = interrupt::register_handler(boot.index, interrupt_handler) else {
        kprintln!("base-kernel: power: no interrupt vector for the SCI");
        return;
    };
    if let Err(message) = ioapic::route_isa(fadt.sci, SCI, registration.vector, boot.hardware_id) {
        kprintln!("base-kernel: power: the SCI cannot be routed: {message}");
        return;
    }
    // Kept for the machine's life.
    core::mem::forget(registration);
    for event in blocks(fadt) {
        outw(event + u16::from(fadt.pm1_event_length / 2), POWER_BUTTON);
    }
}

/// The PM1 event blocks present.
fn blocks(fadt: &Fadt) -> impl Iterator<Item = u16> {
    [fadt.pm1a_event, fadt.pm1b_event]
        .into_iter()
        .filter(|&block| block != 0)
}

/// The SCI: a press of the power button, cleared before the CPU takes interrupts again.
fn interrupt_handler() {
    let Some(Some(power)) = POWER.get() else {
        return;
    };
    let mut pressed = false;
    for event in blocks(&power.fadt) {
        if inw(event) & POWER_BUTTON != 0 {
            outw(event, POWER_BUTTON);
            pressed = true;
        }
    }
    if pressed {
        signal::raise(signal::SIGTERM);
    }
}

/// Enter soft-off, if ACPI describes it; returns if it does not, or if the machine does not stop.
pub fn off() {
    let Some(Some(Power {
        fadt,
        soft_off: Some((a, b)),
    })) = POWER.get()
    else {
        return;
    };
    // Hardware-reduced: the sleep type and sleep enable, at once (ACPI 6, section 4.8.3.7).
    if let Some(control) = fadt.sleep_control {
        control.write((a & 7) << 2 | 1 << 5);
        return;
    }
    // As ACPICA does: clear waking, then write the sleep types, and then sleep enable with them, to PM1a and then PM1b.
    for event in blocks(fadt) {
        outw(event, WAKE);
    }
    // Without allocating: exits from panics and faults come here, perhaps with the heap's lock held or the heap exhausted.
    let values = [(fadt.pm1a_control, *a), (fadt.pm1b_control, *b)].map(|(control, sleep_type)| {
        let value = if control != 0 { inw(control) } else { 0 };
        let value = value & !(SLEEP_TYPE_MASK | SLEEP_ENABLE);
        (
            control,
            value | u16::from(sleep_type & 7) << SLEEP_TYPE_SHIFT,
        )
    });
    for (control, value) in values {
        if control != 0 {
            outw(control, value);
        }
    }
    for (control, value) in values {
        if control != 0 {
            outw(control, value | SLEEP_ENABLE);
        }
    }
}
