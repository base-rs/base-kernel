// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use std::io::Read;

fn contents() -> Contents<'static> {
    Contents {
        loader: b"loader",
        kernel: &[7; 10_000],
        command_line: "ip=dhcp -- 60",
    }
}

/// The file at `path` in the FAT file system `volume`.
fn read(volume: &[u8], path: &str) -> Vec<u8> {
    let file_system =
        fatfs::FileSystem::new(Cursor::new(volume.to_vec()), fatfs::FsOptions::new()).unwrap();
    let mut bytes = Vec::new();
    file_system
        .root_dir()
        .open_file(path)
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(file_system.fat_type(), fatfs::FatType::Fat32);
    bytes
}

#[test]
fn makes_the_partition() {
    let volume = partition(&contents(), 40 << 20).unwrap();
    assert_eq!(read(&volume, "EFI/BOOT/BOOTX64.EFI"), b"loader");
    assert_eq!(read(&volume, "base-kernel/kernel"), [7; 10_000]);
    assert_eq!(read(&volume, "base-kernel/command-line"), b"ip=dhcp -- 60");
    // Too small for FAT32, or for the files.
    assert!(partition(&contents(), 1 << 20).is_err());
    let large = Contents {
        kernel: &vec![0; 50 << 20],
        ..contents()
    };
    assert!(partition(&large, 40 << 20).is_err());
}

#[test]
fn writes_the_disk() {
    let directory = std::env::temp_dir().join(format!("base-kernel-image-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let output = directory.join("disk.raw");
    write(&output, &contents(), 64 << 20).unwrap();
    let disk = std::fs::read(&output).unwrap();
    assert_eq!(disk.len(), 64 << 20);
    assert_eq!(&disk[512..520], b"EFI PART");
    let layout = gpt::Layout::new(64 << 20).unwrap();
    let start = layout.partition_offset() as usize;
    let volume = &disk[start..start + layout.partition_size() as usize];
    assert_eq!(read(volume, "base-kernel/command-line"), b"ip=dhcp -- 60");
    // Too small; and somewhere that cannot be written.
    assert_eq!(
        write(&output, &contents(), 1 << 20).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    assert!(write(&directory.join("missing/disk.raw"), &contents(), 64 << 20).is_err());
    assert!(
        write(
            &output,
            &Contents {
                kernel: &vec![0; 70 << 20],
                ..contents()
            },
            64 << 20
        )
        .is_err()
    );
    std::fs::remove_dir_all(&directory).unwrap();
}
