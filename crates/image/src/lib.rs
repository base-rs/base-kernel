// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Disk images that boot through UEFI, as clouds boot them: a GPT disk (`gpt`) with one partition, an EFI system partition formatted FAT32 (`fat`), holding base-kernel's loader where firmware looks without being configured (`\EFI\BOOT\BOOTX64.EFI`, or `BOOTAA64.EFI` for an aarch64 loader, `loader_path`), the kernel (`\base-kernel\kernel`) and its command line (`\base-kernel\command-line`), which the loader reads (`crates/boot`).

use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;

pub mod fat;
pub mod gpt;

/// A sector, as GPT and FAT address the disk.
pub const SECTOR: u64 = 512;

/// What goes on the disk.
pub struct Contents<'a> {
    pub loader: &'a [u8],
    pub kernel: &'a [u8],
    pub command_line: &'a str,
}

/// PE's machine types, in its COFF header, of the loaders whose path differs from x86_64's.
const MACHINE_AARCH64: u16 = 0xAA64;

/// Where firmware looks for `loader`, by the machine its PE header names: `\EFI\BOOT\BOOTAA64.EFI` for aarch64's, and x86_64's `BOOTX64.EFI` for any other.
pub fn loader_path(loader: &[u8]) -> &'static str {
    let machine = loader
        .get(0x3C..0x40)
        .map(|offset| u32::from_le_bytes(offset.try_into().unwrap()) as usize)
        // An offset of 32 bits, which 6 more cannot overflow.
        .and_then(|offset| loader.get(offset..offset + 6))
        .filter(|header| header.starts_with(b"PE\0\0"))
        .map(|header| u16::from_le_bytes([header[4], header[5]]));
    if machine == Some(MACHINE_AARCH64) {
        "EFI/BOOT/BOOTAA64.EFI"
    } else {
        "EFI/BOOT/BOOTX64.EFI"
    }
}

impl Contents<'_> {
    /// The partition's files.
    fn files(&self) -> [fat::File<'_>; 3] {
        [
            fat::File {
                path: loader_path(self.loader),
                bytes: self.loader,
            },
            fat::File {
                path: "base-kernel/kernel",
                bytes: self.kernel,
            },
            fat::File {
                path: "base-kernel/command-line",
                bytes: self.command_line.as_bytes(),
            },
        ]
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Write a disk image to `output`: of `size` bytes, or the smallest that holds `contents`, sparse but for what is written.
pub fn write(output: &Path, contents: &Contents<'_>, size: Option<u64>) -> io::Result<()> {
    let files = contents.files();
    let needed = fat::minimum_sectors(&files).expect("the partition's paths are valid") * SECTOR;
    let size = size.unwrap_or_else(|| gpt::Layout::disk_for(needed));
    let layout = gpt::Layout::new(size).ok_or_else(|| invalid("the disk is too small"))?;
    let volume = fat::volume(
        &files,
        layout.partition_size() / SECTOR,
        layout.partition_offset() / SECTOR,
    )
    .map_err(invalid)?;
    let mut file = File::create(output)?;
    // The GPT's structures, then the volume's pieces, at their offsets; the rest stays sparse.
    let pieces = layout.structures().into_iter().chain(
        volume
            .into_iter()
            .map(|(offset, bytes)| (layout.partition_offset() + offset, bytes)),
    );
    file.set_len(size)
        .and_then(|()| {
            pieces.into_iter().try_for_each(|(offset, bytes)| {
                file.seek(SeekFrom::Start(offset))
                    .and_then(|_| file.write_all(&bytes))
            })
        })
        .and_then(|()| file.sync_all())
}

#[cfg(test)]
mod tests;
