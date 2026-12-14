// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A thread that overflows its stack faults on the guard page below it: the kernel reports the overflow and exits with status 70.

use base_kernel_system as _;

// Unbounded on purpose: it ends at the guard page.
#[allow(unconditional_recursion)]
fn recurse(level: u64) -> u64 {
    let padding = std::hint::black_box([level; 64]);
    1 + recurse(level + 1) + padding[63] - level
}

fn main() {
    let result = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| recurse(0))
        .unwrap()
        .join();
    println!("unreachable: the overflow returned {result:?}");
}
