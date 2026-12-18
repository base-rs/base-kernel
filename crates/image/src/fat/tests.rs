// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use std::io::{Cursor, Read};

const FILES: [File<'static>; 4] = [
    File {
        path: "EFI/BOOT/BOOTX64.EFI",
        bytes: b"loader",
    },
    File {
        path: "base-kernel/kernel",
        bytes: &[7; 2000],
    },
    File {
        path: "base-kernel/command-line",
        bytes: b"",
    },
    File {
        path: "a-name-longer-than-thirteen-units.txt",
        bytes: b"long",
    },
];

/// The volume of `sectors`, assembled from its pieces.
fn assemble(files: &[File<'_>], sectors: u64) -> Vec<u8> {
    let mut volume = vec![0; (sectors * SECTOR) as usize];
    for (offset, bytes) in volume_pieces(files, sectors) {
        volume[offset as usize..offset as usize + bytes.len()].copy_from_slice(&bytes);
    }
    volume
}

fn volume_pieces(files: &[File<'_>], sectors: u64) -> Vec<(u64, Vec<u8>)> {
    volume(files, sectors, 2048).unwrap()
}

/// The file at `path`, read back with another implementation.
fn read(volume: &[u8], path: &str) -> Vec<u8> {
    let file_system =
        fatfs::FileSystem::new(Cursor::new(volume.to_vec()), fatfs::FsOptions::new()).unwrap();
    assert_eq!(file_system.fat_type(), fatfs::FatType::Fat32);
    assert_eq!(file_system.volume_label(), "BASE-KERNEL");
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
fn writes_files_another_implementation_reads() {
    let sectors = minimum_sectors(&FILES).unwrap();
    let volume = assemble(&FILES, sectors);
    assert_eq!(read(&volume, "EFI/BOOT/BOOTX64.EFI"), b"loader");
    assert_eq!(
        read(&volume, "efi/boot/bootx64.efi"),
        b"loader",
        "without regard to case"
    );
    assert_eq!(read(&volume, "base-kernel/kernel"), [7; 2000]);
    assert_eq!(read(&volume, "base-kernel/command-line"), b"");
    assert_eq!(
        read(&volume, "a-name-longer-than-thirteen-units.txt"),
        b"long"
    );
    // The same files, the same volume.
    assert_eq!(
        volume_pieces(&FILES, sectors),
        volume_pieces(&FILES, sectors)
    );
}

#[test]
fn lays_out_directories_as_the_specification_requires() {
    let sectors = minimum_sectors(&FILES).unwrap();
    let volume = assemble(&FILES, sectors);
    let fat = fat_sectors(sectors);
    let data = ((RESERVED + FATS * fat) * SECTOR) as usize;
    let cluster = |number: u32| &volume[data + (number - ROOT) as usize * 512..][..512];
    // The root: the label, then EFI, short, then base-kernel's long name and its alias.
    let root = cluster(ROOT);
    assert_eq!(&root[..11], LABEL);
    assert_eq!(root[11], VOLUME);
    assert_eq!(&root[32..43], b"EFI        ");
    assert_eq!(root[32 + 11], DIRECTORY);
    assert_eq!(
        root[64] & 0x40,
        0x40,
        "the last of a long name's entries first"
    );
    assert_eq!(root[64 + 11], LONG_NAME);
    assert_eq!(&root[96..107], b"BASEKE~1   ");
    let efi = u32::from(u16::from_le_bytes([root[32 + 26], root[32 + 27]]));
    // In a subdirectory: `.` first, `..` second, the root's cluster written as 0.
    let directory = cluster(efi);
    assert_eq!(&directory[..11], b".          ");
    assert_eq!(
        u16::from_le_bytes([directory[26], directory[27]]),
        efi as u16
    );
    assert_eq!(&directory[32..43], b"..         ");
    assert_eq!(u16::from_le_bytes([directory[58], directory[59]]), 0);
    let boot = u32::from(u16::from_le_bytes([directory[64 + 26], directory[64 + 27]]));
    // Deeper, `..` names its parent.
    let deeper = cluster(boot);
    assert_eq!(u16::from_le_bytes([deeper[58], deeper[59]]), efi as u16);
    // The boot sector, its backup, and FSInfo's free count.
    assert_eq!(&volume[..512], &volume[6 * 512..7 * 512]);
    assert_eq!(u32::from_le_bytes(volume[28..32].try_into().unwrap()), 2048);
    assert_eq!(&volume[510..512], &[0x55, 0xAA]);
    let free = u32::from_le_bytes(volume[512 + 488..512 + 492].try_into().unwrap());
    assert!(free > 60_000);
}

#[test]
fn names() {
    assert_eq!(short_name("BOOTX64.EFI"), Some(*b"BOOTX64 EFI"));
    assert_eq!(short_name("EFI"), Some(*b"EFI        "));
    for long in [
        "kernel",
        "",
        ".EFI",
        "NINECHARS",
        "A.LONG",
        "A.B.C",
        "SP CE",
    ] {
        assert_eq!(short_name(long), None, "{long}");
    }
    // Aliases avoid those taken.
    let first = alias("command-line", &[]);
    assert_eq!(&first, b"COMMAN~1   ");
    assert_eq!(&alias("command-line", &[first]), b"COMMAN~2   ");
    let many: Vec<[u8; 11]> = (1..10)
        .map(|number| {
            let mut short = *b"COMMAN~    ";
            short[7] = b'0' + number as u8;
            short
        })
        .collect();
    assert_eq!(&alias("command-line", &many), b"COMMA~10   ");
    // A name of exactly thirteen units: no terminator, nor padding.
    let entries = named("thirteen-unit", b"THIRTE~1   ", ARCHIVE, 0, 0);
    assert_eq!(entries.len(), 2);
    assert_eq!(&entries[0][28..32], &[b'i', 0, b't', 0]);
}

#[test]
fn keeps_aliases_from_later_short_names() {
    let files = [
        File {
            path: "kernel",
            bytes: b"lower",
        },
        File {
            path: "KERNEL~1",
            bytes: b"upper",
        },
    ];
    let volume = assemble(&files, minimum_sectors(&files).unwrap());
    assert_eq!(read(&volume, "kernel"), b"lower");
    assert_eq!(read(&volume, "KERNEL~1"), b"upper");
}

#[test]
fn refuses_what_cannot_be() {
    let one = |path| [File { path, bytes: b"" }];
    let long = "x".repeat(256);
    for path in ["", "a//b", "./a", "a/..", &long] {
        assert_eq!(
            minimum_sectors(&one(path)),
            Err("a file's path has an empty or reserved name"),
            "{path}"
        );
    }
    let clash = "two files have the same path, or a file's is another's directory";
    let twice = [
        File {
            path: "a",
            bytes: b"",
        },
        File {
            path: "A",
            bytes: b"",
        },
    ];
    assert_eq!(minimum_sectors(&twice).err(), Some(clash));
    let under = [
        File {
            path: "a",
            bytes: b"",
        },
        File {
            path: "a/b",
            bytes: b"",
        },
    ];
    assert_eq!(minimum_sectors(&under).err(), Some(clash));
    // Within a directory already made.
    let nested = [
        File {
            path: "a/b",
            bytes: b"",
        },
        File {
            path: "a//c",
            bytes: b"",
        },
    ];
    assert_eq!(
        minimum_sectors(&nested).err(),
        Some("a file's path has an empty or reserved name")
    );
    // Clusters just short of a mebibyte's boundary: the FATs' sectors need one more.
    let tight = vec![0; (2048 * 50 - 40) * 512];
    let tight = [File {
        path: "t",
        bytes: &tight,
    }];
    let sectors = minimum_sectors(&tight).unwrap();
    assert_eq!(sectors, 2048 * 51);
    assert!(volume(&tight, sectors, 0).is_ok());
    assert_eq!(
        volume(&one("a/b/"), 1 << 20, 0).err(),
        Some("a file's path has an empty or reserved name")
    );
    // Too few sectors for FAT32, or for the files.
    let small = "the partition is too small for FAT32 and the files";
    assert_eq!(volume(&FILES, 40_000, 0).err(), Some(small));
    assert_eq!(volume(&FILES, 0, 0).err(), Some(small));
    let large = [File {
        path: "large",
        bytes: &vec![0; 40 << 20],
    }];
    assert_eq!(volume(&large, 70_000, 0).err(), Some(small));
    // Enough for them: more sectors than the fewest FAT32 takes.
    assert!(minimum_sectors(&large).unwrap() > 80_000);
    assert!(volume(&large, minimum_sectors(&large).unwrap(), 0).is_ok());
}
