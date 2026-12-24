// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! base-kernel's UEFI loader, the parts independent of UEFI, so that they test on the host: reading the kernel's image, an ELF on x86_64 (`elf`) and a Linux arm64 Image on aarch64 (`arm64_image`), describing memory as PVH does from UEFI's memory map (`memory_map`), and laying out the start information the kernel reads (`start_info`). The loader itself, `main.rs`, builds for `x86_64-unknown-uefi` and `aarch64-unknown-uefi`.

#![no_std]

extern crate alloc;

pub mod arm64_image;
pub mod elf;
pub mod memory_map;
pub mod start_info;
