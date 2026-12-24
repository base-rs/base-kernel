// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! PVH's start information (`hvm_start_info`, version 1), as the kernel's `boot_info` reads it: written into one block of memory the loader reserves, with the memory map and the command line after it, so that the kernel may keep referring to them; and, where the loader read the firmware's clock, one module (`hvm_modlist_entry`), named `wall-clock`, the time it read and the counter's value then (`WallClock`), as machines without a clock of their own the kernel reads, as Arm's described by ACPI, need.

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

/// A module's entry (`hvm_modlist_entry`): its bytes' address and size, and its name's address, a NUL-terminated string.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Module {
    pub address: u64,
    pub size: u64,
    pub command_line: u64,
    pub reserved: u64,
}

/// The wall-clock module's name, and its bytes: the time the firmware's clock said, in seconds and nanoseconds since the Unix epoch, and the value then of the counter the kernel keeps time by (on aarch64, the generic timer's virtual counter).
pub const WALL_CLOCK: &[u8; 11] = b"wall-clock\0";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct WallClock {
    pub seconds: u64,
    pub nanoseconds: u64,
    pub counter: u64,
}

/// Where each part goes within a block at `base` of `size` bytes, for a command line of `command_line` bytes and up to `regions` regions: the start information, the wall-clock module's entry, its bytes and its name, the regions, and the command line with its NUL; `None` if they do not fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub start_info: u64,
    pub module: u64,
    pub wall_clock: u64,
    pub module_name: u64,
    pub memory_map: u64,
    pub regions: usize,
    pub command_line: u64,
}

impl Layout {
    pub fn new(base: u64, size: usize, command_line: usize, regions: usize) -> Option<Self> {
        let module = size_of::<StartInfo>().next_multiple_of(8);
        let wall_clock = module + size_of::<Module>();
        let module_name = wall_clock + size_of::<WallClock>();
        let memory_map = (module_name + WALL_CLOCK.len()).next_multiple_of(8);
        let line = memory_map.checked_add(regions.checked_mul(size_of::<Region>())?)?;
        (line.checked_add(command_line.checked_add(1)?)? <= size).then_some(Self {
            start_info: base,
            module: base + module as u64,
            wall_clock: base + wall_clock as u64,
            module_name: base + module_name as u64,
            memory_map: base + memory_map as u64,
            regions,
            command_line: base + line as u64,
        })
    }

    /// The wall-clock module's entry, naming its bytes where the layout puts them.
    pub fn wall_clock_module(&self) -> Module {
        Module {
            address: self.wall_clock,
            size: size_of::<WallClock>() as u64,
            command_line: self.module_name,
            reserved: 0,
        }
    }

    /// The start information for `entries` regions of the map, and `rsdp`; with the wall-clock module, if `wall_clock`.
    pub fn start_info(&self, entries: usize, rsdp: u64, wall_clock: bool) -> StartInfo {
        StartInfo {
            magic: MAGIC,
            version: 1,
            flags: 0,
            module_count: u32::from(wall_clock),
            modules: if wall_clock { self.module } else { 0 },
            command_line: self.command_line,
            rsdp,
            memory_map: self.memory_map,
            memory_map_entries: entries as u32,
            reserved: 0,
        }
    }
}

/// The seconds since the Unix epoch of a time as UEFI's clock gives it (UEFI 2.10, section 8.3.1): a date and time, local to `time_zone`, its offset in minutes, such that UTC is the local time plus it, or 2047, unspecified, taken as UTC; `None` for a time before the epoch, or a field out of its range. A leap second, 60, is the next minute's first, as Unix time has none.
pub fn unix_seconds(
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    time_zone: i16,
) -> Option<u64> {
    const UNSPECIFIED: i16 = 2047;
    let valid = year >= 1970
        && (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        // A leap second's 60, as the next minute's first.
        && second <= 60
        && (time_zone == UNSPECIFIED || (-1440..=1440).contains(&time_zone));
    if !valid {
        return None;
    }
    // Days since the epoch of the civil date (Howard Hinnant's `days_from_civil`), its years counted from March, so that February's leap day ends one.
    let (year, month, day) = (i64::from(year), i64::from(month), i64::from(day));
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let offset = if time_zone == UNSPECIFIED {
        0
    } else {
        i64::from(time_zone) * 60
    };
    let seconds = days * 86_400
        + i64::from(hour) * 3600
        + i64::from(minute) * 60
        + i64::from(second)
        + offset;
    u64::try_from(seconds).ok()
}

#[cfg(test)]
mod tests;
