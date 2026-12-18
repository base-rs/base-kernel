// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A GUID partition table (UEFI 2.10, section 5) with one partition, the EFI system partition, from 1 MiB to the last whole mebibyte of the disk's usable space: the protective MBR, the primary header and entries at the start, and their backups at the end. The GUIDs are fixed, so that an image is the same for the same contents.

use crate::SECTOR;

/// The first usable sector, after the protective MBR, the header and the entries.
const FIRST_USABLE: u64 = 2 + ENTRY_SECTORS;

const ENTRIES: u64 = 128;
const ENTRY_SIZE: u64 = 128;
/// The sectors the entries take: 128 entries of 128 bytes.
const ENTRY_SECTORS: u64 = ENTRIES * ENTRY_SIZE / SECTOR;
/// Where the partition begins: 1 MiB, aligned for every common block size.
const FIRST: u64 = 2048;
const HEADER_SIZE: u32 = 92;

/// The EFI system partition's type, C12A7328-F81F-11D2-BA4B-00A0C93EC93B, in GPT's mixed-endian form.
const EFI_SYSTEM: [u8; 16] = guid(
    0xC12A_7328,
    0xF81F,
    0x11D2,
    [0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B],
);
const DISK: [u8; 16] = guid(
    0x6261_7365,
    0x2D6B,
    0x4572,
    [0x8E, 0x65, 0x6C, 0x2D, 0x64, 0x69, 0x73, 0x6B],
);
const PARTITION: [u8; 16] = guid(
    0x6261_7365,
    0x2D6B,
    0x4572,
    [0x8E, 0x65, 0x6C, 0x2D, 0x65, 0x73, 0x70, 0x00],
);

/// A GUID's bytes: its first three fields little-endian, the rest as written.
const fn guid(first: u32, second: u16, third: u16, rest: [u8; 8]) -> [u8; 16] {
    let [a, b, c, d] = first.to_le_bytes();
    let [e, f] = second.to_le_bytes();
    let [g, h] = third.to_le_bytes();
    [
        a, b, c, d, e, f, g, h, rest[0], rest[1], rest[2], rest[3], rest[4], rest[5], rest[6],
        rest[7],
    ]
}

/// CRC-32 (IEEE 802.3, reflected), as GPT's headers check themselves and their entries.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// Where everything goes on a disk of a given size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The disk's last sector, where the backup header goes.
    last: u64,
}

impl Layout {
    /// The layout of a disk of `size` bytes, a whole number of sectors with room for a partition of a mebibyte or more; `None` otherwise.
    pub fn new(size: u64) -> Option<Self> {
        let layout = Self {
            last: (size / SECTOR).checked_sub(1)?,
        };
        (size.is_multiple_of(SECTOR) && layout.last >= 2 * FIRST + ENTRY_SECTORS).then_some(layout)
    }

    /// The size of the smallest disk, a whole number of mebibytes, whose partition holds `partition` bytes: the first mebibyte, the partition, and one after it, for the backup table.
    pub fn disk_for(partition: u64) -> u64 {
        let mebibyte = FIRST * SECTOR;
        mebibyte + partition.next_multiple_of(mebibyte) + mebibyte
    }

    /// The last usable sector, before the backup entries.
    fn last_usable(&self) -> u64 {
        self.last - ENTRY_SECTORS - 1
    }

    /// The partition's last sector: the last before a whole mebibyte, among the usable ones.
    fn partition_last(&self) -> u64 {
        (self.last_usable() + 1) / FIRST * FIRST - 1
    }

    pub fn partition_offset(&self) -> u64 {
        FIRST * SECTOR
    }

    pub fn partition_size(&self) -> u64 {
        (self.partition_last() + 1 - FIRST) * SECTOR
    }

    /// The partition entries: the EFI system partition, then empty ones.
    fn entries(&self) -> Vec<u8> {
        let mut entries = vec![0; (ENTRIES * ENTRY_SIZE) as usize];
        entries[..16].copy_from_slice(&EFI_SYSTEM);
        entries[16..32].copy_from_slice(&PARTITION);
        entries[32..40].copy_from_slice(&FIRST.to_le_bytes());
        entries[40..48].copy_from_slice(&self.partition_last().to_le_bytes());
        for (index, unit) in "EFI system partition".encode_utf16().enumerate() {
            entries[56 + 2 * index..58 + 2 * index].copy_from_slice(&unit.to_le_bytes());
        }
        entries
    }

    /// A header at sector `at`, its backup at `other`, its entries at `entries`.
    fn header(&self, at: u64, other: u64, entries: u64, entries_crc: u32) -> Vec<u8> {
        let mut header = vec![0; SECTOR as usize];
        header[..8].copy_from_slice(b"EFI PART");
        header[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        header[12..16].copy_from_slice(&HEADER_SIZE.to_le_bytes());
        header[24..32].copy_from_slice(&at.to_le_bytes());
        header[32..40].copy_from_slice(&other.to_le_bytes());
        header[40..48].copy_from_slice(&FIRST_USABLE.to_le_bytes());
        header[48..56].copy_from_slice(&self.last_usable().to_le_bytes());
        header[56..72].copy_from_slice(&DISK);
        header[72..80].copy_from_slice(&entries.to_le_bytes());
        header[80..84].copy_from_slice(&(ENTRIES as u32).to_le_bytes());
        header[84..88].copy_from_slice(&(ENTRY_SIZE as u32).to_le_bytes());
        header[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let crc = crc32(&header[..HEADER_SIZE as usize]);
        header[16..20].copy_from_slice(&crc.to_le_bytes());
        header
    }

    /// The protective MBR: one partition of type 0xEE over the disk, or as much of it as 32 bits address.
    fn protective_mbr(&self) -> Vec<u8> {
        let mut mbr = vec![0; SECTOR as usize];
        mbr[446..462].copy_from_slice(&[
            0, 0x00, 0x02, 0x00, 0xEE, 0xFF, 0xFF, 0xFF, 1, 0, 0, 0, 0, 0, 0, 0,
        ]);
        let sectors = u32::try_from(self.last).unwrap_or(u32::MAX);
        mbr[458..462].copy_from_slice(&sectors.to_le_bytes());
        mbr[510..512].copy_from_slice(&[0x55, 0xAA]);
        mbr
    }

    /// Each structure to write, and its offset: the protective MBR, the primary header and entries, and the backup entries and header.
    pub fn structures(&self) -> Vec<(u64, Vec<u8>)> {
        let entries = self.entries();
        let crc = crc32(&entries);
        let backup_entries = self.last - ENTRY_SECTORS;
        vec![
            (0, self.protective_mbr()),
            (SECTOR, self.header(1, self.last, 2, crc)),
            (2 * SECTOR, entries.clone()),
            (backup_entries * SECTOR, entries),
            (
                self.last * SECTOR,
                self.header(self.last, 1, backup_entries, crc),
            ),
        ]
    }
}

#[cfg(test)]
mod tests;
