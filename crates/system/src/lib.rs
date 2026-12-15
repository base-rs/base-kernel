// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The base-kernel kernel: boot, memory, threads, time and devices, compiled into the application for `x86_64-unknown-hermit`.
//!
//! The image boots through PVH (`arch::x86_64::boot`), builds the identity map and heap, makes the boot code the main thread (`thread`), starts the other CPUs into their idle loops, and enters the standard library, which runs `main`. The standard library reaches the kernel through the functions in `abi`. See [the architecture](https://github.com/base-rs/base-kernel/blob/main/context/architecture.md).

// The kernel exists only for its target; elsewhere, such as in host builds of the workspace, the crate is empty.
#![cfg(target_os = "hermit")]
#![no_std]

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

/// How long boot waits for DHCP's first lease before starting the program, which may then find itself without an address until one is granted.
const DHCP_WAIT: u64 = 10_000_000_000;

/// Set up the network: loopback always, and a virtio-net device if there is one, configured by `ip=ADDRESS/PREFIX`, with `gateway=ADDRESS` optionally naming a router, or by DHCP with `ip=dhcp` or without `ip=`; with a queue pair, and so a shard of the network, for each CPU, as far as the device has them. With DHCP, boot waits up to `DHCP_WAIT` for a lease.
fn start_network<'a>(parameters: impl Iterator<Item = &'a [u8]> + Clone) {
    use drivers::net::virtio::{self, VirtioNet};
    let parameter = |name: &[u8]| {
        parameters
            .clone()
            .find_map(|word| word.strip_prefix(name))
            .and_then(|value| core::str::from_utf8(value).ok())
    };
    let device = drivers::pci::functions()
        .into_iter()
        .find(|function| function.vendor == virtio::VENDOR && function.device_id == virtio::DEVICE)
        .and_then(|function| {
            VirtioNet::new(function, cpu::count())
                .inspect_err(|message| kprintln!("base-kernel: virtio-net: {message}"))
                .ok()
        });
    let Some(device) = device else {
        network::init(None);
        return;
    };
    let mac = base_kernel_net::ethernet::MacAddress(device.mac());
    let address = match parameter(b"ip=") {
        None | Some("dhcp") => None,
        Some(text) => match base_kernel_net::ipv4::Cidr::parse(text) {
            Some(address) => Some(address),
            None => {
                kprintln!("base-kernel: network {mac}: cannot parse ip={text}");
                network::init(None);
                return;
            }
        },
    };
    let gateway = parameter(b"gateway=").and_then(|text| {
        let gateway = base_kernel_net::ipv4::Address::parse(text);
        if gateway.is_none() {
            kprintln!(
                "base-kernel: network {mac}: cannot parse gateway={text}; continuing without one"
            );
        }
        gateway
    });
    let pairs = device.into_pairs();
    let queues = pairs.len();
    match (address, gateway) {
        (None, _) => kprintln!("base-kernel: network {mac} by DHCP, {queues} queue pairs"),
        (Some(address), Some(gateway)) => {
            kprintln!("base-kernel: network {mac} {address} via {gateway}, {queues} queue pairs")
        }
        (Some(address), None) => {
            kprintln!("base-kernel: network {mac} {address}, {queues} queue pairs")
        }
    }
    network::init(Some((
        pairs,
        base_kernel_net::Interface {
            mac,
            address: address.unwrap_or(base_kernel_net::ipv4::Cidr::UNSPECIFIED),
            gateway: gateway.filter(|_| address.is_some()),
        },
        address.is_none(),
    )));
    if address.is_none() {
        // No owner polls the shards before the program starts: poll them all, since the device chooses which queue receives the server's broadcasts.
        let deadline = time::monotonic_nanoseconds() + DHCP_WAIT;
        let mut wakers = alloc::vec::Vec::new();
        while network::lease().is_none() && time::monotonic_nanoseconds() < deadline {
            for index in 0..network::count() {
                network::poll(index, &mut wakers);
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

    // SAFETY: The standard library's entry runs `main` and never returns.
    unsafe { runtime_entry(argc, argv, env) }
}
