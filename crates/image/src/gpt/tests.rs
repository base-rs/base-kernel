// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;

const SIZE: u64 = 64 << 20;

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

#[test]
fn checks_crc32() {
    // The standard check value.
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(b""), 0);
}

#[test]
fn encodes_guids() {
    // At run time too, rather than only in constants.
    assert_eq!(
        guid(
            0xC12A_7328,
            0xF81F,
            0x11D2,
            [0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B]
        ),
        EFI_SYSTEM
    );
    assert_eq!(
        EFI_SYSTEM,
        [
            0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E,
            0xC9, 0x3B
        ]
    );
}

#[test]
fn needs_room() {
    assert_eq!(Layout::new(0), None);
    assert_eq!(Layout::new(SIZE + 1), None, "a whole number of sectors");
    assert_eq!(
        Layout::new(2 << 20),
        None,
        "room for a mebibyte of partition"
    );
    assert!(Layout::new(3 << 20).is_some());
    // The disk for a partition: a mebibyte before, and one after.
    assert_eq!(Layout::disk_for(1), 3 << 20);
    assert_eq!(Layout::disk_for(40 << 20), 42 << 20);
    assert_eq!(
        Layout::new(Layout::disk_for(40 << 20))
            .unwrap()
            .partition_size(),
        40 << 20
    );
}

#[test]
fn writes_both_headers_and_their_entries() {
    let layout = Layout::new(SIZE).unwrap();
    let last = SIZE / SECTOR - 1;
    assert_eq!(layout.partition_offset(), 1 << 20);
    // To the last whole mebibyte before the backup table.
    assert_eq!(layout.partition_size(), 62 << 20);
    let structures = layout.structures();
    let offsets: Vec<u64> = structures.iter().map(|(offset, _)| *offset).collect();
    assert_eq!(
        offsets,
        [0, SECTOR, 2 * SECTOR, (last - 32) * SECTOR, last * SECTOR]
    );
    let mbr = &structures[0].1;
    assert_eq!(mbr[450], 0xEE);
    assert_eq!(u32_at(mbr, 454), 1);
    assert_eq!(u32_at(mbr, 458), last as u32);
    assert_eq!(&mbr[510..], &[0x55, 0xAA]);
    let entries = &structures[2].1;
    assert_eq!(entries, &structures[3].1);
    assert_eq!(&entries[..16], &EFI_SYSTEM);
    assert_eq!(u64_at(entries, 32), 2048);
    assert_eq!(u64_at(entries, 40), (63 << 20) / SECTOR - 1);
    assert_eq!(&entries[56..60], &[b'E', 0, b'F', 0]);
    assert!(entries[128..].iter().all(|&byte| byte == 0));
    for (header, at, other, table) in [
        (&structures[1].1, 1, last, 2),
        (&structures[4].1, last, 1, last - 32),
    ] {
        assert_eq!(&header[..8], b"EFI PART");
        assert_eq!(u64_at(header, 24), at);
        assert_eq!(u64_at(header, 32), other);
        assert_eq!(u64_at(header, 40), 34);
        assert_eq!(u64_at(header, 48), last - 33);
        assert_eq!(u64_at(header, 72), table);
        assert_eq!(u32_at(header, 88), crc32(entries));
        // The header's checksum, over itself with the field zeroed.
        let mut zeroed = header[..92].to_vec();
        zeroed[16..20].fill(0);
        assert_eq!(u32_at(header, 16), crc32(&zeroed));
    }
    // A disk beyond 2 TiB: the protective MBR covers what 32 bits reach.
    let large = Layout::new(4 << 40).unwrap();
    assert_eq!(u32_at(&large.structures()[0].1, 458), u32::MAX);
}
