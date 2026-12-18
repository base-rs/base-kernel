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
