// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Disk images that boot through UEFI, as clouds boot them: a GPT disk (`gpt`) with one partition, an EFI system partition formatted FAT32, holding base-kernel's loader where firmware looks without being configured (`\EFI\BOOT\BOOTX64.EFI`), the kernel (`\base-kernel\kernel`) and its command line (`\base-kernel\command-line`), which the loader reads (`crates/boot`).

use std::fs::File;
use std::io::{self, Cursor, Seek, SeekFrom, Write};
use std::path::Path;

pub mod gpt;

/// A sector, as GPT and FAT address the disk.
pub const SECTOR: u64 = 512;

/// The smallest partition: FAT32 needs 65,525 clusters, of 512 bytes here, besides its tables, or it is FAT16 by definition.
pub const MINIMUM_PARTITION: u64 = 40 << 20;

/// What goes on the disk.
pub struct Contents<'a> {
    pub loader: &'a [u8],
    pub kernel: &'a [u8],
    pub command_line: &'a str,
}

/// The EFI system partition's FAT32 file system, of `size` bytes, holding `contents`.
pub fn partition(contents: &Contents<'_>, size: u64) -> io::Result<Vec<u8>> {
    if size < MINIMUM_PARTITION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the partition is too small for FAT32",
        ));
    }
    let mut volume = Cursor::new(vec![0; size as usize]);
    // 512-byte clusters, so that a small partition still has the clusters FAT32 needs.
    let options = fatfs::FormatVolumeOptions::new()
        .fat_type(fatfs::FatType::Fat32)
        .bytes_per_cluster(512)
        .volume_label(*b"BASE-KERNEL");
    fatfs::format_volume(&mut volume, options)
        .and_then(|()| fatfs::FileSystem::new(&mut volume, fatfs::FsOptions::new()))
        .and_then(|file_system| {
            let root = file_system.root_dir();
            let file = |directory: &fatfs::Dir<'_, _>, name: &str, bytes: &[u8]| {
                directory
                    .create_file(name)
                    .and_then(|mut file| file.write_all(bytes))
            };
            root.create_dir("EFI")
                .and_then(|efi| efi.create_dir("BOOT"))
                .and_then(|boot| file(&boot, "BOOTX64.EFI", contents.loader))
                .and_then(|()| root.create_dir("base-kernel"))
                .and_then(|directory| {
                    file(&directory, "kernel", contents.kernel).and_then(|()| {
                        file(&directory, "command-line", contents.command_line.as_bytes())
                    })
                })
        })?;
    Ok(volume.into_inner())
}

/// Write a disk image of `size` bytes, sparse where it can be, to `output`.
pub fn write(output: &Path, contents: &Contents<'_>, size: u64) -> io::Result<()> {
    let layout = gpt::Layout::new(size)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the disk is too small"))?;
    let partition = partition(contents, layout.partition_size())?;
    let mut file = File::create(output)?;
    // The GPT's structures, then the partition, at their offsets; the rest stays sparse.
    let parts = layout
        .structures()
        .into_iter()
        .chain([(layout.partition_offset(), partition)]);
    file.set_len(size)
        .and_then(|()| {
            parts.into_iter().try_for_each(|(offset, bytes)| {
                file.seek(SeekFrom::Start(offset))
                    .and_then(|_| file.write_all(&bytes))
            })
        })
        .and_then(|()| file.sync_all())
}

#[cfg(test)]
mod tests;
