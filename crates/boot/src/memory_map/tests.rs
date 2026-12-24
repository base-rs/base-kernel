// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;

fn region(address: u64, size: u64, kind: u32) -> Region {
    Region {
        address,
        size,
        kind,
        reserved: 0,
    }
}

#[test]
fn maps_uefi_types() {
    for uefi in [1, 2, 3, 4, 7] {
        assert_eq!(kind(uefi, 0), RAM);
    }
    assert_eq!(kind(9, 0), ACPI);
    assert_eq!(kind(10, 0), ACPI_NVS);
    // Reserved, runtime services, unusable, devices, persistent, and the loader's own; write-back, but for the firmware's own types, as devices' never are.
    for uefi in [0, 5, 6, 8, 11, 12, 13, 14, 0x8000_0000] {
        assert_eq!(kind(uefi, 0), RESERVED, "{uefi}");
    }
    for uefi in [0, 5, 6] {
        assert_eq!(kind(uefi, 1 << 3), FIRMWARE, "{uefi}");
    }
    for uefi in [8, 11, 12, 0x8000_0000] {
        assert_eq!(kind(uefi, 1 << 3), RESERVED, "{uefi}");
    }
}

#[test]
fn sorts_and_merges() {
    let mut regions = [Region::default(); 8];
    let entries = [
        (0x10_0000, 0x100, 7),
        (0, 0xA0, 3),
        // Adjacent RAM of another UEFI type: merged.
        (0xA_0000, 0x60, 4),
        (0x20_0000, 0x10, 0x8000_0000),
        (0x21_0000, 1, 9),
        // Empty: left out.
        (0x30_0000, 0, 7),
        // RAM, but not adjacent: separate.
        (0x40_0000, 0x10, 7),
    ];
    let count = convert(
        entries
            .into_iter()
            .map(|(address, pages, uefi)| (address, pages, uefi, 0)),
        &mut regions,
    );
    assert_eq!(
        &regions[..count],
        &[
            region(0, 0x20_0000, RAM),
            region(0x20_0000, 0x1_0000, RESERVED),
            region(0x21_0000, 0x1000, ACPI),
            region(0x40_0000, 0x1_0000, RAM),
        ]
    );
}

#[test]
fn keeps_the_lowest_when_full() {
    let mut regions = [Region::default(); 2];
    // Kinds alternate, so that nothing merges.
    let entries = [
        (0x5000, 1, 7),
        (0x3000, 1, 5),
        (0x1000, 1, 7),
        (0x9000, 1, 5),
    ];
    let count = convert(
        entries
            .into_iter()
            .map(|(address, pages, uefi)| (address, pages, uefi, 0)),
        &mut regions,
    );
    assert_eq!(
        &regions[..count],
        &[
            region(0x1000, 0x1000, RAM),
            region(0x3000, 0x1000, RESERVED)
        ]
    );
    assert_eq!(convert([(0, 1, 7, 0)].into_iter(), &mut []), 0);
    // What merges takes no room: the reserved region stays, though a third entry came.
    let entries = [(0x5000, 1, 5), (0, 1, 7), (0x1000, 1, 7)];
    let count = convert(
        entries
            .into_iter()
            .map(|(address, pages, uefi)| (address, pages, uefi, 0)),
        &mut regions,
    );
    assert_eq!(
        &regions[..count],
        &[region(0, 0x2000, RAM), region(0x5000, 0x1000, RESERVED)]
    );
    // Merged into a region after it, too, and through a third once sorted.
    let mut regions = [Region::default(); 4];
    let entries = [
        (0x2000, 1, 7),
        (0x1000, 1, 7),
        (0, 1, 7),
        (0x4000, 1, 7),
        (0x3000, 1, 7),
    ];
    let count = convert(
        entries
            .into_iter()
            .map(|(address, pages, uefi)| (address, pages, uefi, 0)),
        &mut regions,
    );
    assert_eq!(&regions[..count], &[region(0, 0x5000, RAM)]);
}
