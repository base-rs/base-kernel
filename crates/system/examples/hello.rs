// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A standard-library program on the base-kernel kernel: output, arguments, the environment, allocation, time, entropy (through `HashMap`'s random keys) and exit.

use base_kernel_system as _;

use std::{
    collections::HashMap,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn main() {
    println!("Hello from base-kernel!");
    let start = Instant::now();

    let arguments: Vec<String> = std::env::args().collect();
    println!("arguments: {arguments:?}");
    println!("GREETING: {:?}", std::env::var("GREETING"));

    let numbers: Vec<u64> = (1..=100_000).collect();
    let words: HashMap<&str, usize> = ["alpha", "beta", "gamma"].into_iter().zip(1..).collect();
    println!(
        "sum {}, map {:?}",
        numbers.iter().sum::<u64>(),
        words.get("beta")
    );

    std::thread::sleep(Duration::from_millis(20));
    println!("slept; elapsed {:?}", start.elapsed());
    println!(
        "wall clock: {:?} since the Unix epoch",
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap()
    );
    println!(
        "a thread returned {:?}",
        std::thread::spawn(|| 6 * 7).join()
    );
}
