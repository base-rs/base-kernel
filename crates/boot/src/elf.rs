// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The kernel's image: a static 64-bit x86 ELF executable, whose loadable segments go at their physical addresses, and whose `BaseKernel` note of type 1 names the 64-bit entry (see the kernel's `arch::x86_64::boot`).

use alloc::vec::Vec;
use core::ops::Range;

const PT_LOAD: u32 = 1;
const PT_NOTE: u32 = 4;
const NOTE_NAME: &[u8] = b"BaseKernel\0";
const NOTE_ENTRY: u32 = 1;

/// A segment to load: its bytes in the file, and where it goes, with how much memory it takes there, the rest zeroed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub address: u64,
    pub file: Range<usize>,
    pub memory_size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub segments: Vec<Segment>,
    /// The 64-bit entry.
    pub entry: u64,
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    bytes
        .get(offset..)
        .and_then(<[u8]>::first_chunk)
        .map(|bytes| u16::from_le_bytes(*bytes))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    bytes
        .get(offset..)
        .and_then(<[u8]>::first_chunk)
        .map(|bytes| u32::from_le_bytes(*bytes))
}

fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    bytes
        .get(offset..)
        .and_then(<[u8]>::first_chunk)
        .map(|bytes| u64::from_le_bytes(*bytes))
}

/// The entry a note section names, if it has the `BaseKernel` note.
fn note_entry(notes: &[u8]) -> Option<u64> {
    let mut offset = 0;
    // Each note's sizes and type, then its name and descriptor, each padded to four bytes.
    while let Some(header) = notes.get(offset..).and_then(<[u8]>::first_chunk::<12>) {
        let field = |at: usize| {
            u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
        };
        let (name_size, descriptor_size, kind) = (field(0) as usize, field(4) as usize, field(8));
        let name = offset + 12;
        let descriptor = name + name_size.next_multiple_of(4);
        if notes.get(name..name + name_size)? == NOTE_NAME
            && kind == NOTE_ENTRY
            && descriptor_size == 8
        {
            return u64_at(notes, descriptor);
        }
        offset = descriptor + descriptor_size.next_multiple_of(4);
    }
    None
}

/// Read the image in `bytes`, checking that every segment lies within it.
pub fn parse(bytes: &[u8]) -> Result<Image, &'static str> {
    const MALFORMED: &str = "the kernel image is malformed";
    if bytes.get(..4) != Some(b"\x7FELF") {
        return Err("the kernel image is not an ELF file");
    }
    // 64-bit, little-endian, an executable, for x86-64.
    if bytes.get(4..6) != Some(&[2, 1])
        || u16_at(bytes, 16) != Some(2)
        || u16_at(bytes, 18) != Some(62)
    {
        return Err("the kernel image is not a 64-bit x86 executable");
    }
    let headers = u64_at(bytes, 0x20).ok_or(MALFORMED)? as usize;
    let header_size = usize::from(u16_at(bytes, 0x36).ok_or(MALFORMED)?);
    let count = usize::from(u16_at(bytes, 0x38).ok_or(MALFORMED)?);
    if header_size < 56 {
        return Err(MALFORMED);
    }
    let mut segments = Vec::new();
    let mut entry = None;
    for index in 0..count {
        // Beyond the file, if it overflows, and so malformed.
        let header = headers.saturating_add(index * header_size);
        let kind = u32_at(bytes, header).ok_or(MALFORMED)?;
        let offset = u64_at(bytes, header + 8).ok_or(MALFORMED)? as usize;
        let address = u64_at(bytes, header + 24).ok_or(MALFORMED)?;
        let file_size = u64_at(bytes, header + 32).ok_or(MALFORMED)? as usize;
        let memory_size = u64_at(bytes, header + 40).ok_or(MALFORMED)?;
        let file = offset..offset.checked_add(file_size).ok_or(MALFORMED)?;
        if file.end > bytes.len() || file_size as u64 > memory_size {
            return Err(MALFORMED);
        }
        match kind {
            PT_LOAD => segments.push(Segment {
                address,
                file,
                memory_size,
            }),
            PT_NOTE => entry = entry.or_else(|| note_entry(&bytes[file])),
            _ => {}
        }
    }
    let entry = entry.ok_or("the kernel image has no 64-bit entry (no BaseKernel note): is it base-kernel's, and up to date?")?;
    Ok(Image { segments, entry })
}

impl Image {
    /// The pages the segments take, in order and merged where they touch or share a page, as page-aligned ranges of addresses: so that each page is allocated once, though two segments share it.
    pub fn pages(&self, page: u64) -> Vec<Range<u64>> {
        let mut ranges: Vec<Range<u64>> = self
            .segments
            .iter()
            .filter(|segment| segment.memory_size > 0)
            .map(|segment| {
                let start = segment.address / page * page;
                start..(segment.address + segment.memory_size).next_multiple_of(page)
            })
            .collect();
        ranges.sort_unstable_by_key(|range| range.start);
        let mut merged: Vec<Range<u64>> = Vec::new();
        for range in ranges {
            match merged.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => merged.push(range),
            }
        }
        merged
    }
}

#[cfg(test)]
mod tests;
