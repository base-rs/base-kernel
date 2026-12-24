// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The base-kernel kernel: boot, memory, threads, time and devices, compiled into the application for `x86_64-unknown-hermit`.
//!
//! The image boots through PVH (`arch::x86_64::boot`), builds the identity map and heap, makes the boot code the main thread (`thread`), starts the other CPUs into their idle loops, and enters the standard library, which runs `main`. The standard library reaches the kernel through the functions in `abi`. See [the architecture](https://github.com/base-rs/base-kernel/blob/main/context/architecture.md).

// The kernel exists only for its target; elsewhere, such as in host builds of the workspace, the crate is empty.
#![cfg(target_os = "hermit")]
#![no_std]

// A platform's image needs a way to time and to reach PCI: at least one of each; and virtio-net, if it has it, one of virtio's transports (see `Cargo.toml`). An image with no network driver has loopback alone.
#[cfg(not(any(feature = "timer-tsc-deadline", feature = "timer-apic-oneshot")))]
compile_error!("enable `timer-tsc-deadline` or `timer-apic-oneshot`, or a `platform-…` feature");
#[cfg(not(any(feature = "pci-ecam", feature = "pci-ports")))]
compile_error!("enable `pci-ecam` or `pci-ports`, or a `platform-…` feature");
#[cfg(all(
    feature = "virtio-net",
    not(any(feature = "virtio-modern", feature = "virtio-legacy"))
))]
compile_error!("`virtio-net` needs `virtio-modern` or `virtio-legacy`, or a `platform-…` feature");
#[cfg(all(
    feature = "network-driver",
    not(any(feature = "virtio-net", feature = "gvnic"))
))]
compile_error!("`network-driver` comes with a driver: enable one, such as `virtio-net`");

extern crate alloc;

pub mod abi;
pub mod acpi;
#[path = "arch/x86_64/mod.rs"]
pub mod arch;
pub mod boot_info;
pub mod console;
pub mod cpu;
pub mod drivers;
pub mod exit;
pub mod interrupt;
pub mod memory;
pub mod network;
pub mod power;
#[cfg(feature = "profiler")]
pub mod profile;
pub mod signal;
pub mod thread;
pub mod time;
pub mod tls;

/// Data written on the boot CPU before other CPUs start, or written by the hypervisor, and read through raw pointers.
pub(crate) struct BootCell<T>(core::cell::UnsafeCell<T>);

// SAFETY: Each use documents why its accesses do not race: boot-time initialization on one CPU, or hypervisor updates read through version checks.
unsafe impl<T> Sync for BootCell<T> {}

impl<T> BootCell<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(core::cell::UnsafeCell::new(value))
    }

    pub(crate) const fn get(&self) -> *mut T {
        self.0.get()
    }
}

use core::alloc::Layout;
use core::ffi::c_char;

unsafe extern "C" {
    /// The standard library's entry: it initializes the environment, runs `main`, and exits.
    fn runtime_entry(argc: i32, argv: *const *const c_char, env: *const *const c_char) -> !;
}

/// Stop with a message, for failures before the standard library runs.
fn fail(message: &str) -> ! {
    kprintln!("base-kernel: {message}");
    exit::exit(exit::ABORT_STATUS)
}

/// Copy `words` into NUL-terminated strings and a null-terminated array of pointers to them, on the heap.
fn c_strings<'a>(words: impl Iterator<Item = &'a [u8]> + Clone) -> *const *const c_char {
    let count = words.clone().count();
    let array =
        memory::allocate(Layout::array::<*const c_char>(count + 1).expect("argument array"))
            .cast::<*const c_char>();
    if array.is_null() {
        fail("out of memory for the arguments");
    }
    for (index, word) in words.enumerate() {
        let string = memory::allocate(Layout::array::<u8>(word.len() + 1).expect("argument"));
        if string.is_null() {
            fail("out of memory for the arguments");
        }
        // SAFETY: Both allocations are large enough for what is written.
        unsafe {
            core::ptr::copy_nonoverlapping(word.as_ptr(), string, word.len());
            string.add(word.len()).write(0);
            array.add(index).write(string.cast());
        }
    }
    // SAFETY: The array has room for the terminating null.
    unsafe { array.add(count).write(core::ptr::null()) };
    array
}

/// Nanoseconds, shown as seconds to the millisecond.
pub(crate) struct Seconds(pub(crate) u64);

impl core::fmt::Display for Seconds {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let milliseconds = self.0 / 1_000_000;
        write!(
            formatter,
            "{}.{:03} s",
            milliseconds / 1_000,
            milliseconds % 1_000
        )
    }
}

#[cfg(feature = "ipv4")]
/// How long boot waits for DHCP's first lease before starting the program, which may then find itself without an address until one is granted.
const DHCP_WAIT: u64 = 10_000_000_000;

/// Set up the network: loopback always, and the first network device the image has a driver for, if there is one (`drivers::net::probe`), configured for each family as the boot parameters say (`base_kernel_net::parameters`): by default, IPv4 by DHCP and IPv6 by SLAAC; with a queue pair, and so a shard of the network, for each CPU, as far as the device has them. With DHCP, boot waits up to `DHCP_WAIT` for a lease. Parameters that cannot be parsed leave the device unused.
fn start_network<'a>(parameters: impl Iterator<Item = &'a [u8]> + Clone) {
    use base_kernel_net::parameters::{Ipv4, Ipv6, Parameters};
    // Parsed before the device is set up, which some of them configure; said once its address is known.
    let words = parameters.filter_map(|word| core::str::from_utf8(word).ok());
    let parsed = Parameters::parse(words);
    if let Ok((
        Parameters {
            interrupt_intervals: Some((receive, transmit)),
            ..
        },
        _,
    )) = &parsed
    {
        drivers::net::set_interrupt_intervals(*receive, *transmit);
    }
    let Some((mac, pairs)) = drivers::net::probe(&drivers::pci::functions(), cpu::count()) else {
        network::init(None);
        return;
    };
    let mac = base_kernel_net::ethernet::MacAddress(mac);
    let configuration = match parsed {
        Ok((configuration, warnings)) => {
            for warning in warnings {
                kprintln!("base-kernel: network {mac}: {warning}");
            }
            configuration
        }
        Err(message) => {
            kprintln!("base-kernel: network {mac}: {message}");
            network::init(None);
            return;
        }
    };
    let queues = pairs.len();
    let ipv4 = match configuration.ipv4 {
        Ipv4::Dhcp => alloc::string::String::from("by DHCP"),
        Ipv4::Static {
            address,
            gateway: Some(gateway),
        } => alloc::format!("{address} via {gateway}"),
        Ipv4::Static { address, .. } => alloc::format!("{address}"),
        Ipv4::Off => alloc::string::String::from("off"),
    };
    let ipv6 = match configuration.ipv6 {
        Ipv6::Slaac => alloc::string::String::from("by SLAAC"),
        Ipv6::Static {
            address,
            prefix,
            gateway: Some(gateway),
        } => alloc::format!("{address}/{} via {gateway}", prefix.length()),
        Ipv6::Static {
            address, prefix, ..
        } => alloc::format!("{address}/{}", prefix.length()),
        Ipv6::Off => alloc::string::String::from("off"),
    };
    let offload = if configuration.offload {
        ""
    } else {
        ", offloads off"
    };
    kprintln!(
        "base-kernel: network {mac}: IPv4 {ipv4}, IPv6 {ipv6}, {queues} queue pairs{offload}"
    );
    #[cfg(feature = "ipv4")]
    let dhcp = configuration.ipv4 == Ipv4::Dhcp;
    #[cfg(feature = "ipv4")]
    network::TRACING_DHCP.store(dhcp, core::sync::atomic::Ordering::Relaxed);
    network::init(Some((pairs, mac, configuration)));
    #[cfg(feature = "ipv4")]
    if dhcp {
        // No owner polls the shards before the program starts: poll them all, since the device chooses which queue receives the server's replies.
        let deadline = time::monotonic_nanoseconds() + DHCP_WAIT;
        let mut wakers = alloc::vec::Vec::new();
        // Each queue pair's interrupt, armed as an owner arms it before it waits, once a poll finds nothing: gVNIC's DQO device writes completions back only while it is, after the first, which disarms it. Routed first, to this CPU, recording it only, since gVNIC's interrupts fired into a masked entry and armed again were not delivered once routed; a pair whose interrupts cannot be is never armed.
        let routed: alloc::vec::Vec<bool> = (0..network::count())
            .map(|index| network::with(index, network::Shard::route_to_recorder))
            .collect();
        let mut armed = alloc::vec![false; routed.len()];
        while network::lease().is_none() && time::monotonic_nanoseconds() < deadline {
            for index in 0..routed.len() {
                if network::poll(index, &mut wakers) {
                    armed[index] = false;
                } else if routed[index] && !armed[index] {
                    armed[index] = network::with(index, network::Shard::prepare_wait);
                }
            }
            wakers.clear();
            core::hint::spin_loop();
        }
        if network::lease().is_none() {
            kprintln!("base-kernel: network {mac}: no DHCP lease yet; starting without an address");
        }
    }
}

/// Called by the startup trampoline on each application processor, in 64-bit mode on its idle stack.
extern "C" fn application_processor_main(index: usize) -> ! {
    let setup = || -> Result<(), &'static str> {
        arch::enable_fsgsbase()?;
        // SAFETY: `index` is this CPU's entry, and FSGSBASE is enabled.
        unsafe { cpu::enter(&cpu::all()[index]) };
        arch::exceptions::load();
        arch::gdt::init()?;
        arch::apic::init()
    };
    setup().unwrap_or_else(|message| fail(message));
    arch::smp::STARTED.store(true, core::sync::atomic::Ordering::Release);
    thread::scheduler::idle_entry(index)
}

/// Called by the boot code in 64-bit mode, on the boot stack, with the physical address of the PVH start information.
#[unsafe(no_mangle)]
extern "C" fn kernel_main(start_info: usize) -> ! {
    console::init();
    kprintln!("base-kernel: booting");
    arch::enable_fsgsbase().unwrap_or_else(|message| fail(message));
    arch::exceptions::init();
    // SAFETY: The boot code passed the PVH start information.
    let info = unsafe { boot_info::read(start_info) }.unwrap_or_else(|message| fail(message));
    // SAFETY: Only the boot CPU runs, and nothing has used memory, the clock or thread-locals yet.
    unsafe {
        memory::init(&info).unwrap_or_else(|message| fail(message));
        time::init().unwrap_or_else(|message| fail(message));
        tls::init();
    }
    // When the kernel was entered, as nearly as the clock, just set up, can say: the firmware's and loader's share of booting.
    let entered = time::monotonic_nanoseconds();
    kprintln!(
        "base-kernel: entered {} after the machine started",
        Seconds(entered)
    );
    arch::gdt::init().unwrap_or_else(|message| fail(message));
    arch::apic::disable_legacy_pic();
    arch::apic::init().unwrap_or_else(|message| fail(message));
    // SAFETY: The ACPI tables are below 4 GiB, which is identity-mapped.
    unsafe { acpi::init(info.rsdp) }.unwrap_or_else(|message| fail(message));
    let mut apic_ids = acpi::cpus().unwrap_or_else(|message| fail(message));
    let boot_apic_id = arch::apic::id();
    let Some(boot_position) = apic_ids.iter().position(|&id| id == boot_apic_id) else {
        fail("the MADT does not list the boot CPU");
    };
    apic_ids.swap(0, boot_position);
    let thread_bits = arch::thread_bits();
    // Every core's first thread before any second, the boot CPU first, so that threads placed on CPUs in turn, as shards' owners are, take a core each before any shares one, however the MADT lists them.
    if let Some(bits) = thread_bits.filter(|&bits| bits > 0) {
        let boot = apic_ids[0];
        apic_ids.sort_by_key(|&id| (id & ((1 << bits) - 1), id >> bits));
        let at = apic_ids
            .iter()
            .position(|&id| id == boot)
            .expect("the boot CPU is listed");
        apic_ids[..=at].rotate_right(1);
    }
    // Which CPUs are a core's hyperthreads, so that a serial log says how its work was placed.
    let cores = match thread_bits {
        Some(bits) => alloc::format!(
            "; {} a core, cores {:?}",
            match 1u32 << bits {
                1 => alloc::string::String::from("1 thread"),
                threads => alloc::format!("{threads} threads"),
            },
            apic_ids
                .iter()
                .map(|id| id >> bits)
                .collect::<alloc::vec::Vec<_>>()
        ),
        None => alloc::string::String::new(),
    };
    kprintln!(
        "base-kernel: {} CPUs, x2APIC IDs {apic_ids:?}{cores}",
        apic_ids.len()
    );
    cpu::init(apic_ids);
    // SAFETY: Entry 0 is the boot CPU's, and FSGSBASE is enabled.
    unsafe { cpu::enter(&cpu::all()[0]) };
    // The power button and Ctrl-C, on the boot CPU, which takes their interrupts.
    power::init();
    if let Err(message) = console::enable_input() {
        kprintln!("base-kernel: console input: {message}; Ctrl-C does nothing");
    }

    // Kernel parameters come before `--`, and the program's arguments after it. `env=KEY=VALUE` sets an environment variable.
    let command_line = info.command_line;
    let split = command_line
        .windows(2)
        .position(|window| window == b"--")
        .unwrap_or(command_line.len());
    let words = |bytes: &'static [u8]| {
        bytes
            .split(u8::is_ascii_whitespace)
            .filter(|word| !word.is_empty())
    };
    let parameters = words(&command_line[..split]);
    thread::scheduler::configure(parameters.clone());
    start_network(parameters.clone());
    let arguments = words(command_line.get(split + 2..).unwrap_or(&[]));
    let program: &'static [u8] = b"base-kernel";
    let argv = c_strings(core::iter::once(program).chain(arguments.clone()));
    let env = c_strings(parameters.filter_map(|word| word.strip_prefix(b"env=")));
    let argc = 1 + arguments.count() as i32;

    let Some(main_tls) = tls::ThreadLocals::new() else {
        fail("out of memory for the main thread's thread-locals");
    };
    // SAFETY: On the boot CPU, after `cpu::enter`.
    unsafe { thread::start_main(main_tls) }.unwrap_or_else(|message| fail(message));

    // The boot information has been consumed, so the trampoline may overwrite low memory.
    for cpu in &cpu::all()[1..] {
        let Some(stack) = thread::idle_stack() else {
            fail("out of memory for an idle stack");
        };
        // SAFETY: On the boot CPU, one CPU at a time, with the kernel's page table.
        if !unsafe {
            arch::smp::start(
                cpu.apic_id,
                cpu.index,
                stack,
                memory::page_table(),
                application_processor_main,
            )
        } {
            kprintln!(
                "base-kernel: cpu {} (APIC {}) did not start",
                cpu.index,
                cpu.apic_id
            );
            exit::exit(exit::FAULT_STATUS);
        }
    }

    // When the program starts, by kvmclock, which counts from when the machine was made, so that the firmware's and loader's time is counted too, as a cloud's boot time is; and the kernel's share, with the wait for a lease.
    let started = time::monotonic_nanoseconds();
    kprintln!(
        "base-kernel: starting the program, {} after the machine started, {} after the kernel was entered",
        Seconds(started),
        Seconds(started.saturating_sub(entered))
    );
    // SAFETY: The standard library's entry runs `main` and never returns.
    unsafe { runtime_entry(argc, argv, env) }
}
