// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;

#[test]
fn lays_out_the_block() {
    let layout = Layout::new(0x1_0000, 4096, 10, 8).unwrap();
    assert_eq!(layout.start_info, 0x1_0000);
    assert_eq!(layout.module, 0x1_0000 + 56);
    assert_eq!(layout.wall_clock, 0x1_0000 + 56 + 32);
    assert_eq!(layout.module_name, 0x1_0000 + 56 + 32 + 24);
    assert_eq!(layout.memory_map, 0x1_0000 + 128);
    assert_eq!(layout.command_line, 0x1_0000 + 128 + 8 * 24);
    assert_eq!(layout.regions, 8);
    assert_eq!(size_of::<StartInfo>(), 56);
    // What does not fit: a long command line, or too many regions.
    assert_eq!(Layout::new(0, 4096, 4096, 1), None);
    assert_eq!(Layout::new(0, 4096, 1, 200), None);
    assert_eq!(Layout::new(0, 4096, usize::MAX, 0), None);
    assert_eq!(Layout::new(0, usize::MAX, 0, usize::MAX), None);
    // Overflowing in the sums, rather than the product.
    assert_eq!(Layout::new(0, usize::MAX, 0, usize::MAX / 24), None);
    assert_eq!(Layout::new(0, usize::MAX, usize::MAX - 1, 0), None);
    let info = layout.start_info(3, 0xE_0000, false);
    assert_eq!(
        info,
        StartInfo {
            magic: 0x336E_C578,
            version: 1,
            flags: 0,
            module_count: 0,
            modules: 0,
            command_line: layout.command_line,
            rsdp: 0xE_0000,
            memory_map: layout.memory_map,
            memory_map_entries: 3,
            reserved: 0,
        }
    );
}

#[test]
fn names_the_wall_clock_module() {
    let layout = Layout::new(0x1_0000, 4096, 10, 8).unwrap();
    let info = layout.start_info(3, 0, true);
    assert_eq!((info.module_count, info.modules), (1, layout.module));
    assert_eq!(
        layout.wall_clock_module(),
        Module {
            address: layout.wall_clock,
            size: 24,
            command_line: layout.module_name,
            reserved: 0,
        }
    );
    assert_eq!(size_of::<Module>(), 32);
}

#[test]
fn converts_uefi_times_to_unix_seconds() {
    const UTC: i16 = 2047;
    assert_eq!(unix_seconds(1970, 1, 1, 0, 0, 0, UTC), Some(0));
    assert_eq!(unix_seconds(2000, 3, 1, 0, 0, 0, UTC), Some(951_868_800));
    // A leap day, and the year 2038's overflow of 32 bits.
    assert_eq!(
        unix_seconds(2024, 2, 29, 12, 34, 56, UTC),
        Some(1_709_210_096)
    );
    assert_eq!(unix_seconds(2038, 1, 19, 3, 14, 8, UTC), Some(1 << 31));
    // Local time to the west of UTC, which is later.
    assert_eq!(
        unix_seconds(2026, 12, 24, 16, 0, 0, 480),
        unix_seconds(2026, 12, 25, 0, 0, 0, 0)
    );
    // A leap second, as the next minute's first.
    assert_eq!(
        unix_seconds(2016, 12, 31, 23, 59, 60, UTC),
        unix_seconds(2017, 1, 1, 0, 0, 0, UTC)
    );
    // Before the epoch, or out of range.
    assert_eq!(unix_seconds(1970, 1, 1, 0, 0, 0, -60), None);
    assert_eq!(unix_seconds(1969, 12, 31, 0, 0, 0, UTC), None);
    for (month, day, hour, minute, second, zone) in [
        (0, 1, 0, 0, 0, UTC),
        (13, 1, 0, 0, 0, UTC),
        (1, 0, 0, 0, 0, UTC),
        (1, 32, 0, 0, 0, UTC),
        (1, 1, 24, 0, 0, UTC),
        (1, 1, 0, 60, 0, UTC),
        (1, 1, 0, 0, 61, UTC),
        (1, 1, 0, 0, 0, 1441),
        (1, 1, 0, 0, 0, -1441),
    ] {
        assert_eq!(
            unix_seconds(2026, month, day, hour, minute, second, zone),
            None
        );
    }
}
