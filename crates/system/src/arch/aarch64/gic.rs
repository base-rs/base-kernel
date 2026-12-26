// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The GICv3 interrupt controller (Arm IHI 0069): its distributor, for shared peripheral interrupts (SPIs) such as a UART's; a redistributor for each CPU, for its software-generated interrupts (SGIs), the kernel's wakes, and its private ones (PPIs), the virtual timer's; and each CPU's interface, its system registers, through which the IRQ path (`exceptions`) takes and ends them.
//!
//! Every interrupt is in group 1, at one priority, so that none preempts another, and ends in two steps (EOImode 1): its priority dropped as it is taken, and it is deactivated then too, but for a kernel handler's, which `end_late_interrupts` deactivates once the handler has run, so that a level-triggered source is quiet before it can interrupt again. Device vectors are LPIs, which MSI-X delivers through an ITS, from `FIRST_LPI`, a block of `interrupt::DEVICE_VECTORS` for each CPU, as an LPI is delivered to one.
//!
//! Built with the profiler, the performance monitors' overflow interrupt (`PERFORMANCE_MONITOR`) has a priority above the rest, and above the priority mask threads then run behind (`PRIORITY_MASKED`), with IRQs unmasked, so that it alone reaches them, as x86_64's non-maskable interrupt does, as Linux's pseudo-NMIs do.

use crate::interrupt::DEVICE_VECTORS;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

/// The first LPI: GICv3 numbers them from 8192.
pub const FIRST_LPI: u32 = 8192;

/// The SGI another CPU sends to wake this one.
pub const WAKE: u32 = 0;

/// The first SPI, and one past the last, of those the IRQ path looks up (`SPI_SLOTS`).
pub const FIRST_SPI: u32 = 32;
pub const SPI_END: u32 = 1020;

/// For each SPI, the boot CPU's slot it raises, plus one; 0 for none. Read by the IRQ path. SPIs are routed to the boot CPU alone, which runs the kernel's handlers.
#[unsafe(no_mangle)]
pub static SPI_SLOTS: [AtomicU8; (SPI_END - FIRST_SPI) as usize] =
    [const { AtomicU8::new(0) }; (SPI_END - FIRST_SPI) as usize];

/// For each of the boot CPU's slots, the SPI routed to it, or 0: what `end_late_interrupts` deactivates.
static SLOT_SPIS: [AtomicU32; DEVICE_VECTORS] = [const { AtomicU32::new(0) }; DEVICE_VECTORS];

/// Each CPU's redistributor, by the CPU's index: its frame, and its processor number, which the ITS may name it by; 0 until the CPU sets it up.
static REDISTRIBUTOR_FRAMES: [AtomicU64; MAXIMUM_CPUS] =
    [const { AtomicU64::new(0) }; MAXIMUM_CPUS];
static PROCESSOR_NUMBERS: [AtomicU64; MAXIMUM_CPUS] = [const { AtomicU64::new(0) }; MAXIMUM_CPUS];

/// The most CPUs whose redistributors are kept, as many as the LPIs have room for (`its`): 16 bits' worth, 57344, of 256 each.
pub const MAXIMUM_CPUS: usize = 224;

/// The ITS's registers, as the device tree or MADT gives them, and their size, as the device tree gives it, or the architecture's 128 KiB, its control and translation frames, as the MADT gives none; 0 without one.
static ITS: AtomicU64 = AtomicU64::new(0);
static ITS_SIZE: AtomicU64 = AtomicU64::new(0);

/// The ITS's registers' size where the firmware gives none: its control frame and its translation frame, 64 KiB each.
const ITS_FRAMES: u64 = 128 << 10;

/// The distributor's registers, and the redistributors' regions, up to four, as the device tree gives them: their addresses and sizes.
static DISTRIBUTOR: AtomicU64 = AtomicU64::new(0);
static REDISTRIBUTORS: [(AtomicU64, AtomicU64); 4] =
    [const { (AtomicU64::new(0), AtomicU64::new(0)) }; 4];

const DISTRIBUTOR_CONTROL: usize = 0x0000;
const DISTRIBUTOR_TYPE: usize = 0x0004;
/// `GICD_TYPER`: LPIs supported.
const TYPE_LPIS: u32 = 1 << 17;
/// `GICD_TYPER2`, GICv4.1's: SGIs may be without an active state (`nASSGIcap`).
const DISTRIBUTOR_TYPE_2: usize = 0x000C;
const TYPE_2_SGIS_WITHOUT_ACTIVE_STATE: u32 = 1 << 8;
const DISTRIBUTOR_GROUP: usize = 0x0080;
const DISTRIBUTOR_ENABLE: usize = 0x0100;
const DISTRIBUTOR_DISABLE: usize = 0x0180;
const DISTRIBUTOR_CLEAR_PENDING: usize = 0x0280;
const DISTRIBUTOR_DEACTIVATE: usize = 0x0380;
const DISTRIBUTOR_PRIORITY: usize = 0x0400;
const DISTRIBUTOR_CONFIGURATION: usize = 0x0C00;
const DISTRIBUTOR_ROUTE: usize = 0x6100;
/// `GICD_CTLR`: affinity routing, groups 1 (non-secure, and, with a single security state, the only) enabled; SGIs without an active state (`nASSGIreq`); and the write pending.
const CONTROL_ENABLE: u32 = (1 << 4) | (1 << 1) | 1;
const CONTROL_SGIS_WITHOUT_ACTIVE_STATE: u32 = 1 << 8;
const REGISTER_WRITE_PENDING: u32 = 1 << 31;

/// A redistributor's frames: its controls, then its SGIs' and PPIs', 64 KiB each; and, where it has virtual LPIs, two more.
const FRAME: u64 = 64 << 10;
/// `GICR_CTLR`, and its write pending (`RWP`): the enables' writes not yet in effect.
#[cfg(feature = "profiler")]
const REDISTRIBUTOR_CONTROL: usize = 0x0000;
#[cfg(feature = "profiler")]
const REDISTRIBUTOR_WRITE_PENDING: u32 = 1 << 3;
const REDISTRIBUTOR_TYPE: usize = 0x0008;
const REDISTRIBUTOR_WAKER: usize = 0x0014;
const TYPE_VIRTUAL_LPIS: u64 = 1 << 1;
const TYPE_LAST: u64 = 1 << 4;
const WAKER_SLEEP: u32 = 1 << 1;
const WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;
const SGI_GROUP: usize = 0x0080;
const SGI_ENABLE: usize = 0x0100;
const SGI_DISABLE: usize = 0x0180;
const SGI_DEACTIVATE: usize = 0x0380;
const SGI_PRIORITY: usize = 0x0400;

/// The one priority every interrupt has, but the profiler's.
const PRIORITY: u8 = 0x80;

/// The performance monitors' overflow interrupt, each CPU's PPI, as the firmware names it, which the profiler samples by, at `SAMPLING_PRIORITY`, and the IRQ path hands to it; `NO_INTERRUPT` without one, or built without the profiler.
pub static PERFORMANCE_MONITOR: AtomicU32 = AtomicU32::new(NO_INTERRUPT);
pub const NO_INTERRUPT: u32 = u32::MAX;

/// The profiler's interrupt's priority, above every other's; and the priority masks: `PRIORITY_MASKED`, between the two, which threads run behind, built with the profiler, and `PRIORITY_UNMASKED`, which lets every priority through. A GIC keeps at least the top four bits of each, and, with two security states, gives non-secure software the top half of its priorities, each value shifted right one and its top bit set, which keeps their order: the priority mask's too, where the firmware keeps group 0's interrupts to itself (`SCR_EL3.FIQ`), as hypervisors give a guest a single security state, and otherwise not, which `init_cpu` finds, and gives no profiler (`mask_unshifted`).
const SAMPLING_PRIORITY: u8 = 0x40;
pub const PRIORITY_MASKED: u64 = 0x60;
pub const PRIORITY_UNMASKED: u64 = 0xFF;

/// Whether the redistributors filter interrupts by the priority mask they last saw (`ICC_CTLR_EL1.PMHE`), so that a write lifting it is made visible to them (`arch::enable_interrupts`), as Linux's `pmr_sync`; never under KVM, whose virtual interface has no such hint.
pub static MASK_HINTS: AtomicBool = AtomicBool::new(false);

/// `GICD_CTLR.DS`: a single security state, whose priorities no view shifts.
#[cfg(feature = "profiler")]
const CONTROL_SINGLE_SECURITY_STATE: u32 = 1 << 6;
/// `ICC_CTLR_EL1`: the priority mask hint, and the priorities' bits, less one.
#[cfg(feature = "profiler")]
const INTERFACE_MASK_HINTS: u64 = 1 << 6;
#[cfg(feature = "profiler")]
const INTERFACE_PRIORITY_BITS_SHIFT: u64 = 8;

/// Record where the distributor's, redistributors' and ITS's registers are, as the device tree or ACPI says, before `init_distributor`: the ITS's address and size, a size of 0 being `ITS_FRAMES`.
pub fn locate(distributor: u64, redistributors: &[(u64, u64)], its: Option<(u64, u64)>) {
    DISTRIBUTOR.store(distributor, Ordering::Relaxed);
    let (its, its_size) = its.unwrap_or((0, 0));
    ITS.store(its, Ordering::Relaxed);
    ITS_SIZE.store(
        if its_size == 0 { ITS_FRAMES } else { its_size },
        Ordering::Relaxed,
    );
    for (slot, &(address, size)) in REDISTRIBUTORS.iter().zip(redistributors) {
        slot.0.store(address, Ordering::Relaxed);
        slot.1.store(size, Ordering::Relaxed);
    }
}

/// Make the GIC's registers addressable where the identity map does not reach them, as QEMU's `virt` machine's redistributors for its CPUs past the 123rd, at 256 GiB: the distributor's, 64 KiB, the ITS's, as large as the firmware says, and every redistributor region. Called before the GIC is set up, while the boot CPU alone runs.
pub fn map_registers() -> Result<(), &'static str> {
    let mut regions = [
        (DISTRIBUTOR.load(Ordering::Relaxed), 64 << 10),
        (
            ITS.load(Ordering::Relaxed),
            ITS_SIZE.load(Ordering::Relaxed),
        ),
    ]
    .into_iter()
    .chain(REDISTRIBUTORS.iter().map(|(address, size)| {
        (
            address.load(Ordering::Relaxed),
            size.load(Ordering::Relaxed),
        )
    }));
    regions.try_for_each(|(address, size)| {
        if address == 0 || size == 0 {
            return Ok(());
        }
        crate::memory::map_device(address, size)
    })
}

fn read(address: u64) -> u32 {
    // SAFETY: The GIC's registers, which the device tree names and the identity map maps as device memory.
    unsafe { super::read32(address as usize) }
}

fn write(address: u64, value: u32) {
    // SAFETY: As for `read`.
    unsafe { super::write32(address as usize, value) }
}

fn read64(address: u64) -> u64 {
    u64::from(read(address)) | (u64::from(read(address + 4)) << 32)
}

/// How many LPIs each slot has: as many events as may be routed to one slot at once, a queue pair's interrupts, as an LPI may be mapped from one event alone (KVM's ITS drops a second).
pub const LPIS_PER_SLOT: u32 = 4;

/// The vector of device slot `slot` on CPU `cpu`: the first of its LPIs, of its CPU's block's (`FIRST_LPI`).
#[inline]
pub const fn device_vector(cpu: usize, slot: usize) -> u32 {
    FIRST_LPI + (cpu * DEVICE_VECTORS + slot) as u32 * LPIS_PER_SLOT
}

/// Set up the distributor, on the boot CPU, before any CPU's interface: affinity routing, and group 1, enabled, with SGIs without an active state where the GIC has them; and the ITS, if the machine has one and the distributor takes LPIs, as many as `its` uses.
///
/// SGIs without an active state are GICv4.1's, which a hypervisor may give its guests' SGIs directly, as Linux asks for where it can (`Enabling SGIs without active state`): KVM then lets a virtual CPU alone on its CPU wait in `WFI` without leaving the guest, which GCE's Axion machines' pings, 6 µs slower than Linux's on a halted CPU, and no slower on a polling one, suggest theirs does too. They change nothing here, the wake SGI only waking, and ending as before: its `ICC_DIR_EL1` write, which deactivates nothing then, is one Linux makes too, splitting its ends. The distributor is disabled first, as the bit may only change while its groups are, and the firmware may have left them enabled.
pub fn init_distributor() -> Result<(), &'static str> {
    let distributor = DISTRIBUTOR.load(Ordering::Relaxed);
    if distributor == 0 {
        return Err("the device tree names no GICv3");
    }
    let control = |value| {
        write(distributor + DISTRIBUTOR_CONTROL as u64, value);
        while read(distributor + DISTRIBUTOR_CONTROL as u64) & REGISTER_WRITE_PENDING != 0 {
            core::hint::spin_loop();
        }
    };
    // `GICD_TYPER2` reads as 0 on a GIC without GICv4.1, as a reserved register; Linux reads it so too, but on Cavium's ThunderX, whose GIC faults on it (erratum 38539), a machine none of the clouds this kernel runs on offers.
    let without_active_state =
        read(distributor + DISTRIBUTOR_TYPE_2 as u64) & TYPE_2_SGIS_WITHOUT_ACTIVE_STATE != 0;
    control(0);
    control(if without_active_state {
        CONTROL_ENABLE | CONTROL_SGIS_WITHOUT_ACTIVE_STATE
    } else {
        CONTROL_ENABLE
    });
    if without_active_state {
        crate::kprintln!("base-kernel: GICv3: SGIs without an active state");
    }
    let its = ITS.load(Ordering::Relaxed);
    let kind = read(distributor + DISTRIBUTOR_TYPE as u64);
    // At least 14 bits where the distributor takes LPIs, as the architecture has it: LPIs from 8192, room for 32 CPUs' at most (`its::cpus_reached`), fewer where a hypervisor limits the LPIs or the ITS has fewer collections.
    let id_bits = ((kind >> 19) & 0x1F) + 1;
    // Without it, the machine boots on, its devices' MSI-X undelivered, as before the ITS was driven.
    if its != 0 {
        let result = if kind & TYPE_LPIS == 0 {
            Err("the distributor takes no LPIs")
        } else {
            super::its::init(its, id_bits, (kind >> 11) & 0x1F)
        };
        if let Err(message) = result {
            crate::kprintln!("base-kernel: GICv3 ITS: {message}; MSI-X is not delivered");
        }
    }
    Ok(())
}

/// The redistributor of the CPU of index `cpu`, its frame and processor number, once the CPU has set it up.
pub fn redistributor_of(cpu: usize) -> Option<(u64, u64)> {
    let frame = REDISTRIBUTOR_FRAMES.get(cpu)?.load(Ordering::Acquire);
    (frame != 0).then(|| (frame, PROCESSOR_NUMBERS[cpu].load(Ordering::Relaxed)))
}

/// This CPU's redistributor: the one whose affinity, in its type register, is this CPU's.
fn redistributor() -> Option<u64> {
    let affinity = u64::from(super::hardware_id());
    for (address, size) in &REDISTRIBUTORS {
        let (mut frame, end) = {
            let address = address.load(Ordering::Relaxed);
            (address, address + size.load(Ordering::Relaxed))
        };
        while frame != 0 && frame < end {
            let kind = read64(frame + REDISTRIBUTOR_TYPE as u64);
            if kind >> 32 == affinity {
                return Some(frame);
            }
            if kind & TYPE_LAST != 0 {
                break;
            }
            frame += if kind & TYPE_VIRTUAL_LPIS != 0 {
                4 * FRAME
            } else {
                2 * FRAME
            };
        }
    }
    None
}

/// Set up this CPU's redistributor and interface, the CPU being entry `index`: awake; its wake SGI and the virtual timer's PPI in group 1, at `PRIORITY`, enabled, and, built with the profiler, the performance monitors' PPI, at `SAMPLING_PRIORITY`; its LPIs, where the ITS is set up; and its interface taking group 1 in two steps, at any priority, or, built with the profiler, behind `PRIORITY_MASKED`, with IRQs unmasked, as threads then run.
pub fn init_cpu(index: usize) -> Result<(), &'static str> {
    let frame = redistributor().ok_or("no GICv3 redistributor is this CPU's")?;
    let processor = (read64(frame + REDISTRIBUTOR_TYPE as u64) >> 8) & 0xFFFF;
    write(
        frame + REDISTRIBUTOR_WAKER as u64,
        read(frame + REDISTRIBUTOR_WAKER as u64) & !WAKER_SLEEP,
    );
    while read(frame + REDISTRIBUTOR_WAKER as u64) & WAKER_CHILDREN_ASLEEP != 0 {
        core::hint::spin_loop();
    }
    let private = frame + FRAME;
    let timer = super::timer::INTERRUPT.load(Ordering::Relaxed);
    if timer >= 32 {
        return Err("the virtual timer's interrupt is not a private one the kernel takes");
    }
    // Nothing the firmware, or a CPU's last run, left enabled or active.
    write(private + SGI_DISABLE as u64, u32::MAX);
    write(private + SGI_DEACTIVATE as u64, u32::MAX);
    write(private + SGI_GROUP as u64, u32::MAX);
    for interrupt in [WAKE, timer] {
        // SAFETY: A byte of the priority registers, which are byte-accessible.
        unsafe {
            super::write8(
                (private + SGI_PRIORITY as u64) as usize + interrupt as usize,
                PRIORITY,
            )
        };
    }
    let mut enabled = (1 << WAKE) | (1 << timer);
    let mut sampled = PERFORMANCE_MONITOR.load(Ordering::Relaxed);
    if sampled != NO_INTERRUPT && (!(16..32).contains(&sampled) || sampled == timer) {
        PERFORMANCE_MONITOR.store(NO_INTERRUPT, Ordering::Relaxed);
        crate::kprintln!(
            "base-kernel: GICv3: the performance monitors' interrupt, {sampled}, is not a private one of their own, so there is no profiler"
        );
        sampled = NO_INTERRUPT;
    }
    if sampled != NO_INTERRUPT {
        // The monitors quiet before their interrupt is enabled, whatever the firmware left them doing; a CPU after the boot CPU found no interrupt for them, or refused it, leaves them as they are, which cannot interrupt it, their interrupt disabled.
        #[cfg(feature = "profiler")]
        crate::profile::reset_monitors();
        let priorities = (private + SGI_PRIORITY as u64) as usize;
        // SAFETY: Bytes of the priority registers, which are byte-accessible.
        let (sampling, other) = unsafe {
            super::write8(priorities + sampled as usize, SAMPLING_PRIORITY);
            (
                super::read8(priorities + sampled as usize),
                super::read8(priorities + timer as usize),
            )
        };
        // A GIC that kept too few of the priorities' bits to tell them apart has no interrupt for the profiler.
        if sampling < other {
            enabled |= 1 << sampled;
        } else {
            PERFORMANCE_MONITOR.store(NO_INTERRUPT, Ordering::Relaxed);
            crate::kprintln!(
                "base-kernel: GICv3: the performance monitors' interrupt cannot be given a priority above the others', {sampling:#x} against {other:#x}, so there is no profiler"
            );
        }
    }
    write(private + SGI_ENABLE as u64, enabled);
    let physical_lpis = read64(frame + REDISTRIBUTOR_TYPE as u64) & 1 != 0;
    // As many CPUs as the ITS's LPIs and collections reach, reported once, by the first CPU past them, rather than by each.
    let reached = super::its::cpus_reached();
    if let Some(cpus) = reached
        && index == cpus
    {
        crate::kprintln!(
            "base-kernel: GICv3 ITS: CPUs from {cpus} on are not delivered MSI-X, as the LPIs and collections the kernel uses reach {cpus} CPUs alone"
        );
    }
    if index < reached.unwrap_or(MAXIMUM_CPUS) && physical_lpis {
        // Kept only for a CPU the ITS reaches, so that no MSI-X entry is routed to one it does not (`arch::check_msi_target`).
        match super::its::init_cpu(frame, processor, index) {
            Ok(()) => {
                PROCESSOR_NUMBERS[index].store(processor, Ordering::Relaxed);
                REDISTRIBUTOR_FRAMES[index].store(frame, Ordering::Release);
            }
            Err(message) => crate::kprintln!(
                "base-kernel: GICv3 ITS: CPU {index}: {message}; its MSI-X is not delivered"
            ),
        }
    }
    // Built with the profiler, the priority mask is the one threads run behind, IRQs unmasked below.
    let mask = if cfg!(feature = "profiler") {
        PRIORITY_MASKED
    } else {
        PRIORITY_UNMASKED
    };
    // SAFETY: This CPU's interface's registers: system register access (`ICC_SRE_EL1.SRE`), the priority mask, no subpriorities, ending in two steps (`ICC_CTLR_EL1.EOImode`), and group 1 enabled.
    unsafe {
        asm!(
            "mrs {value}, icc_sre_el1",
            "orr {value}, {value}, #1",
            "msr icc_sre_el1, {value}",
            "isb",
            "msr icc_pmr_el1, {mask}",
            "msr icc_bpr1_el1, xzr",
            "mrs {value}, icc_ctlr_el1",
            "orr {value}, {value}, #2",
            "msr icc_ctlr_el1, {value}",
            "mov {value}, #1",
            "msr icc_igrpen1_el1, {value}",
            "isb",
            value = out(reg) _,
            mask = in(reg) mask,
            options(nostack),
        )
    };
    #[cfg(feature = "profiler")]
    {
        let control: u64;
        // SAFETY: This CPU's interface's control register, readable once system register access is enabled, as it now is.
        unsafe {
            asm!("mrs {}, icc_ctlr_el1", out(reg) control, options(nomem, nostack, preserves_flags))
        };
        MASK_HINTS.store(control & INTERFACE_MASK_HINTS != 0, Ordering::Relaxed);
        let sampled = PERFORMANCE_MONITOR.load(Ordering::Relaxed);
        if sampled != NO_INTERRUPT && mask_unshifted(control) {
            write(private + SGI_DISABLE as u64, 1 << sampled);
            while read(frame + REDISTRIBUTOR_CONTROL as u64) & REDISTRIBUTOR_WRITE_PENDING != 0 {
                core::hint::spin_loop();
            }
            PERFORMANCE_MONITOR.store(NO_INTERRUPT, Ordering::Relaxed);
            crate::kprintln!(
                "base-kernel: GICv3: the priority mask is not shifted as the interrupts' priorities are, with two security states and group 0's interrupts not the firmware's own, so there is no profiler"
            );
        }
        // SAFETY: Behind the priority mask, only the profiler's interrupt is taken, whose handler preserves every register and returns.
        unsafe { asm!("msr daifclr, #2", options(nostack)) };
    }
    Ok(())
}

/// Whether the interrupts' priorities, as non-secure software sets them, are shifted into the top half (two security states, `GICD_CTLR.DS` clear) and the priority mask is not (group 0's interrupts the kernel's to take, `SCR_EL3.FIQ` clear), so that the mask threads run behind would hold back the profiler's interrupt too; found as Linux's `gic_has_group0` does, by the lowest priority bit the GIC keeps, which a shifted mask's loses. With IRQs masked, the mask put back after.
#[cfg(feature = "profiler")]
fn mask_unshifted(control: u64) -> bool {
    let distributor = DISTRIBUTOR.load(Ordering::Relaxed);
    if read(distributor + DISTRIBUTOR_CONTROL as u64) & CONTROL_SINGLE_SECURITY_STATE != 0 {
        return false;
    }
    let bits = ((control >> INTERFACE_PRIORITY_BITS_SHIFT) & 0b111) + 1;
    let kept: u64;
    // SAFETY: This CPU's priority mask, written and read back with IRQs masked, then put back as `init_cpu` set it.
    unsafe {
        asm!(
            "msr icc_pmr_el1, {probe}",
            "mrs {kept}, icc_pmr_el1",
            "msr icc_pmr_el1, {mask}",
            probe = in(reg) 1u64 << (8 - bits),
            mask = in(reg) PRIORITY_MASKED,
            kept = out(reg) kept,
            options(nostack)
        )
    };
    kept != 0
}

/// Deliver SPI `interrupt`, level-triggered if `level`, to the boot CPU, of `hardware_id`, as its slot `slot`, and enable it.
pub fn route_spi(
    interrupt: u32,
    level: bool,
    hardware_id: u32,
    slot: usize,
) -> Result<(), &'static str> {
    if !(FIRST_SPI..SPI_END).contains(&interrupt) {
        return Err("not a shared peripheral interrupt");
    }
    if crate::cpu::all().first().map(|cpu| cpu.hardware_id) != Some(hardware_id) {
        return Err("SPIs are routed to the boot CPU alone");
    }
    SLOT_SPIS[slot].store(interrupt, Ordering::Relaxed);
    let distributor = DISTRIBUTOR.load(Ordering::Relaxed);
    let (word, bit) = (u64::from(interrupt / 32) * 4, interrupt % 32);
    // Disabled, its disabling in effect, and neither pending nor active, whatever the firmware left, before it is configured, as changing an enabled interrupt's trigger is unpredictable, and an active one would never be taken.
    write(distributor + DISTRIBUTOR_DISABLE as u64 + word, 1 << bit);
    while read(distributor + DISTRIBUTOR_CONTROL as u64) & REGISTER_WRITE_PENDING != 0 {
        core::hint::spin_loop();
    }
    write(
        distributor + DISTRIBUTOR_CLEAR_PENDING as u64 + word,
        1 << bit,
    );
    write(distributor + DISTRIBUTOR_DEACTIVATE as u64 + word, 1 << bit);
    SPI_SLOTS[(interrupt - FIRST_SPI) as usize].store(slot as u8 + 1, Ordering::Release);
    write(
        distributor + DISTRIBUTOR_GROUP as u64 + word,
        read(distributor + DISTRIBUTOR_GROUP as u64 + word) | (1 << bit),
    );
    // SAFETY: A byte of the priority registers, which are byte-accessible.
    unsafe {
        super::write8(
            (distributor + DISTRIBUTOR_PRIORITY as u64) as usize + interrupt as usize,
            PRIORITY,
        )
    };
    let (configuration, field) = (u64::from(interrupt / 16) * 4, (interrupt % 16) * 2);
    let edge = if level { 0 } else { 2 << field };
    write(
        distributor + DISTRIBUTOR_CONFIGURATION as u64 + configuration,
        (read(distributor + DISTRIBUTOR_CONFIGURATION as u64 + configuration) & !(3 << field))
            | edge,
    );
    let route = distributor + DISTRIBUTOR_ROUTE as u64 + u64::from(interrupt - FIRST_SPI) * 8;
    let affinity = super::mpidr(hardware_id);
    write(route, affinity as u32);
    write(route + 4, (affinity >> 32) as u32);
    write(distributor + DISTRIBUTOR_ENABLE as u64 + word, 1 << bit);
    Ok(())
}

/// Wake the CPU of `hardware_id` with the wake SGI. The stores that made its work ready are complete first, as the SGI's register write is not ordered with them otherwise (Linux's `dsb(ishst)` in `gic_ipi_send_mask`).
pub fn send_wake(hardware_id: u32) {
    let mpidr = super::mpidr(hardware_id);
    let (aff0, aff1, aff2, aff3) = (
        mpidr & 0xFF,
        (mpidr >> 8) & 0xFF,
        (mpidr >> 16) & 0xFF,
        (mpidr >> 32) & 0xFF,
    );
    // ICC_SGI1R_EL1: the target's Aff3, Aff2 and Aff1, the range of 16 its Aff0 is in, its bit in that range, and the SGI.
    let value = (aff3 << 48)
        | (aff2 << 32)
        | ((aff0 / 16) << 44)
        | (aff1 << 16)
        | (1 << (aff0 % 16))
        | (u64::from(WAKE) << 24);
    // SAFETY: Sending an SGI only interrupts its target.
    unsafe { asm!("dsb ishst", "msr icc_sgi1r_el1, {}", "isb", in(reg) value, options(nostack)) };
}

/// Deactivate the interrupts of the boot CPU's slots in `slots`, one bit each, whose priority the IRQ path dropped, for handlers that have now run (`interrupt::dispatch`): the SPIs routed to them, as handlers' interrupts are; an LPI has no active state.
pub fn end_late_interrupts(mut slots: u64) {
    while slots != 0 {
        let slot = slots.trailing_zeros() as usize;
        slots &= slots - 1;
        let interrupt = u64::from(SLOT_SPIS[slot].load(Ordering::Relaxed));
        if interrupt != 0 {
            // SAFETY: Deactivating an interrupt this CPU took.
            unsafe { asm!("msr icc_dir_el1, {}", "isb", in(reg) interrupt, options(nostack)) };
        }
    }
}
