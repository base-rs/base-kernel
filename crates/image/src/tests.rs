// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use std::io::{Cursor, Read};

fn contents() -> Contents<'static> {
    Contents {
        loader: b"loader",
        kernel: &[7; 10_000],
        command_line: "ip=dhcp -- 60",
    }
}

/// The file at `path` in the disk's partition.
fn read(disk: &[u8], path: &str) -> Vec<u8> {
    let layout = gpt::Layout::new(disk.len() as u64).unwrap();
    let start = layout.partition_offset() as usize;
    let volume = disk[start..start + layout.partition_size() as usize].to_vec();
    let file_system = fatfs::FileSystem::new(Cursor::new(volume), fatfs::FsOptions::new()).unwrap();
    let mut bytes = Vec::new();
    file_system
        .root_dir()
        .open_file(path)
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

#[test]
fn writes_the_disk() {
    let directory = std::env::temp_dir().join(format!("base-kernel-image-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let output = directory.join("disk.raw");
    // The smallest that holds the contents, a whole number of mebibytes; or as asked.
    write(&output, &contents(), None).unwrap();
    let disk = std::fs::read(&output).unwrap();
    assert_eq!(disk.len() % (1 << 20), 0);
    assert_eq!(&disk[512..520], b"EFI PART");
    assert_eq!(read(&disk, "EFI/BOOT/BOOTX64.EFI"), b"loader");
    assert_eq!(read(&disk, "base-kernel/kernel"), [7; 10_000]);
    assert_eq!(read(&disk, "base-kernel/command-line"), b"ip=dhcp -- 60");
    write(&output, &contents(), Some(64 << 20)).unwrap();
    assert_eq!(std::fs::metadata(&output).unwrap().len(), 64 << 20);
    // Too small for the table, or for the files; and somewhere that cannot be written.
    for size in [1 << 20, 4 << 20] {
        assert_eq!(
            write(&output, &contents(), Some(size)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert!(write(&directory.join("missing/disk.raw"), &contents(), None).is_err());
    std::fs::remove_dir_all(&directory).unwrap();
}

/// A PE header's start, as `loader_path` reads it: the offset at 0x3C, the signature, and the machine.
fn pe(machine: u16) -> Vec<u8> {
    let mut bytes = vec![0; 0x48];
    bytes[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
    bytes[0x40..0x44].copy_from_slice(b"PE\0\0");
    bytes[0x44..0x46].copy_from_slice(&machine.to_le_bytes());
    bytes
}

#[test]
fn places_the_loader_where_firmware_of_its_machine_looks() {
    assert_eq!(loader_path(&pe(0xAA64)), "EFI/BOOT/BOOTAA64.EFI");
    assert_eq!(loader_path(&pe(0x8664)), "EFI/BOOT/BOOTX64.EFI");
    assert_eq!(loader_path(b"loader"), "EFI/BOOT/BOOTX64.EFI");
    let mut truncated = pe(0xAA64);
    truncated.truncate(0x44);
    assert_eq!(loader_path(&truncated), "EFI/BOOT/BOOTX64.EFI");
    let mut unsigned = pe(0xAA64);
    unsigned[0x40] = b'X';
    assert_eq!(loader_path(&unsigned), "EFI/BOOT/BOOTX64.EFI");
}
