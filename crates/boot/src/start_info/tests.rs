// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;

#[test]
fn lays_out_the_block() {
    let layout = Layout::new(0x1_0000, 4096, 10, 8).unwrap();
    assert_eq!(layout.start_info, 0x1_0000);
    assert_eq!(layout.memory_map, 0x1_0000 + 56);
    assert_eq!(layout.command_line, 0x1_0000 + 56 + 8 * 24);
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
    let info = layout.start_info(3, 0xE_0000);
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
