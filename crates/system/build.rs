// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Relink images when aarch64's linker script changes: the script is an input of every aarch64 image's link (`.cargo/config.toml`), which cargo does not otherwise know of.

fn main() {
    println!("cargo::rerun-if-changed=src/arch/aarch64/link.ld");
}
