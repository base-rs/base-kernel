// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! PVH's start information (`hvm_start_info`, version 1), as the kernel's `boot_info` reads it: written into one block of memory the loader reserves, with the memory map and the command line after it, so that the kernel may keep referring to them.

use crate::memory_map::Region;
use core::mem::size_of;

const MAGIC: u32 = 0x336E_C578;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct StartInfo {
    pub magic: u32,
    pub version: u32,
    pub flags: u32,
    pub module_count: u32,
    pub modules: u64,
    pub command_line: u64,
    pub rsdp: u64,
    pub memory_map: u64,
    pub memory_map_entries: u32,
    pub reserved: u32,
}

/// Where each part goes within a block at `base` of `size` bytes, for a command line of `command_line` bytes and up to `regions` regions: the start information, the regions, and the command line with its NUL; `None` if they do not fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub start_info: u64,
    pub memory_map: u64,
    pub regions: usize,
    pub command_line: u64,
}

impl Layout {
    pub fn new(base: u64, size: usize, command_line: usize, regions: usize) -> Option<Self> {
        let memory_map = size_of::<StartInfo>().next_multiple_of(8);
        let line = memory_map.checked_add(regions.checked_mul(size_of::<Region>())?)?;
        (line.checked_add(command_line.checked_add(1)?)? <= size).then_some(Self {
            start_info: base,
            memory_map: base + memory_map as u64,
            regions,
            command_line: base + line as u64,
        })
    }

    /// The start information for `entries` regions of the map, and `rsdp`.
    pub fn start_info(&self, entries: usize, rsdp: u64) -> StartInfo {
        StartInfo {
            magic: MAGIC,
            version: 1,
            flags: 0,
            module_count: 0,
            modules: 0,
            command_line: self.command_line,
            rsdp,
            memory_map: self.memory_map,
            memory_map_entries: entries as u32,
            reserved: 0,
        }
    }
}

#[cfg(test)]
mod tests;
