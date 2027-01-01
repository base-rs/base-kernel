// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! The heap cache's reclaim (`design/per-cpu-heap-cache.md`): a CPU that finds the heap exhausted has the others return the free blocks their caches hold, and takes them. Exits with status 1 if the check fails.
//!
//! This thread exhausts the heap, and frees one block, a hole. Another, on another CPU, takes all of the hole in blocks of a class that CPU caches, and frees them, its cache keeping some, at least a batch however it trims, which split the hole; then it waits, its CPU idle, polling or halted. This thread then asks for a block the size of the hole again, which only the blocks returned make room for, as often as it takes: the reclaim waits for a CPU in a wait until it answers, but for one not yet in a wait, as the other may be when first asked, a few milliseconds only, which an emulated CPU on a busy host may outlast, and each attempt asks again. Nothing here bounds the time: without reclaim, every attempt fails, until the boot's timeout; and a lost wake of the other CPU in a wait hangs the reclaim's own wait, into that timeout, rather than being hidden by a retry. Booted with `heap-cache=off`, the blocks are never kept, and the hole is whole again at once.

use std::alloc::{Layout, alloc, dealloc};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// The hole's size: larger than any class's, so that it is never cached.
const HOLE: usize = 1 << 20;

/// The other CPU's blocks' size: the largest the cache keeps by default.
const BLOCK: usize = 64 << 10;

/// How far the check has gone: 1 once the hole is made, 2 once the other thread has freed its blocks, 3 once this one has asked for the hole again.
static STAGE: AtomicUsize = AtomicUsize::new(0);

/// How many blocks the other thread took from the hole.
static TAKEN: AtomicUsize = AtomicUsize::new(0);

/// The hardware ID of the CPU running the caller: its x2APIC ID, or its MPIDR's affinity fields.
#[cfg(target_os = "hermit")]
fn hardware_id() -> u32 {
    base_kernel_system::arch::hardware_id()
}

/// On the host, where the example only builds, every thread is placed on the one CPU it knows of.
#[cfg(not(target_os = "hermit"))]
fn hardware_id() -> u32 {
    0
}

/// Allocate blocks of `layout` until the heap has none left, or `blocks`, reserved beforehand, so that pushing to it does not allocate, is full. Returns whether the heap had none left.
fn exhaust(layout: Layout, blocks: &mut Vec<*mut u8>) -> bool {
    while blocks.len() < blocks.capacity() {
        // SAFETY: The layout's size is nonzero.
        let block = unsafe { alloc(layout) };
        if block.is_null() {
            return true;
        }
        blocks.push(block);
    }
    false
}

/// Free `blocks`, allocated with `layout`.
fn free(layout: Layout, blocks: &mut Vec<*mut u8>) {
    for block in blocks.drain(..) {
        // SAFETY: Allocated with `layout` by `exhaust`, and not freed.
        unsafe { dealloc(block, layout) };
    }
}

/// Park until `STAGE` reaches `stage`.
fn wait_for(stage: usize) {
    while STAGE.load(Ordering::Acquire) < stage {
        thread::park();
    }
}

fn main() {
    let cpus = thread::available_parallelism().unwrap().get();
    println!("{cpus} CPUs");
    if cpus == 1 {
        println!("FAIL reclaim: needs another CPU");
        std::process::exit(1);
    }
    let hole = Layout::from_size_align(HOLE, 16).unwrap();
    let block = Layout::from_size_align(BLOCK, 16).unwrap();
    // Threads are placed on the CPUs in turn, so the one after one that is placed here is on another.
    while thread::spawn(hardware_id).join().unwrap() != hardware_id() {}
    let here = hardware_id();
    let main = thread::current();
    let other = thread::Builder::new()
        .stack_size(128 << 10)
        .spawn(move || {
            // More than the hole holds, so that taking all of it ends with the heap exhausted.
            let mut blocks = Vec::with_capacity(4 * HOLE / BLOCK);
            wait_for(1);
            let exhausted = exhaust(block, &mut blocks);
            TAKEN.store(blocks.len(), Ordering::Relaxed);
            free(block, &mut blocks);
            STAGE.store(2, Ordering::Release);
            main.unpark();
            // Idle until the check is done, its cache holding what it kept.
            wait_for(3);
            (hardware_id(), exhausted)
        })
        .unwrap();
    // Room for more than `run.sh`'s default of 512 MiB, in either size.
    let (mut holes, mut blocks) = (Vec::with_capacity(4096), Vec::with_capacity(4096));
    let exhausted = exhaust(hole, &mut holes) && exhaust(block, &mut blocks);
    let made = holes.pop();
    if let Some(made) = made {
        // SAFETY: Allocated with `hole` by `exhaust`, and not freed.
        unsafe { dealloc(made, hole) };
    }
    STAGE.store(1, Ordering::Release);
    other.thread().unpark();
    wait_for(2);
    let mut attempts = 0;
    let again = loop {
        attempts += 1;
        // SAFETY: The layout's size is nonzero.
        let block = unsafe { alloc(hole) };
        if !block.is_null() {
            break block;
        }
    };
    STAGE.store(3, Ordering::Release);
    other.thread().unpark();
    let (there, emptied) = other.join().unwrap();
    // SAFETY: Allocated with `hole` above, and not freed.
    unsafe { dealloc(again, hole) };
    free(hole, &mut holes);
    free(block, &mut blocks);
    let taken = TAKEN.load(Ordering::Relaxed);
    let passed = exhausted && made.is_some() && emptied && there != here;
    let detail = if !exhausted || made.is_none() {
        format!(
            "the heap was not exhausted, by {} blocks of {HOLE} bytes and {} of {BLOCK}",
            holes.capacity(),
            blocks.capacity()
        )
    } else if !emptied {
        format!("the hole held more than {taken} blocks of {BLOCK} bytes")
    } else if there == here {
        format!(
            "the other thread was placed on this CPU, of hardware ID {here}, rather than another"
        )
    } else {
        format!(
            "a block of {HOLE} bytes, {}, for hardware ID {here}, at attempt {attempts}, after hardware ID {there} took the hole in {taken} blocks of {BLOCK} bytes, freed them, and idled, the heap otherwise exhausted",
            if made == Some(again) {
                "the hole itself"
            } else {
                "elsewhere than the hole"
            }
        )
    };
    println!("{} reclaim: {detail}", if passed { "ok  " } else { "FAIL" });
    if !passed {
        std::process::exit(1);
    }
}
