// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use alloc::vec;

/// A program header: its type, offset, physical address, and sizes in the file and in memory.
type Header = (u32, u64, u64, u64, u64);

/// An executable with `headers`, followed by `body` at offset 0x200.
fn image(headers: &[Header], body: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0; 0x200];
    bytes[..4].copy_from_slice(b"\x7FELF");
    bytes[4] = 2;
    bytes[5] = 1;
    bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&62u16.to_le_bytes());
    bytes[0x20..0x28].copy_from_slice(&0x40u64.to_le_bytes());
    bytes[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
    bytes[0x38..0x3A].copy_from_slice(&(headers.len() as u16).to_le_bytes());
    for (index, &(kind, offset, address, file, memory)) in headers.iter().enumerate() {
        let at = 0x40 + index * 56;
        bytes[at..at + 4].copy_from_slice(&kind.to_le_bytes());
        bytes[at + 8..at + 16].copy_from_slice(&offset.to_le_bytes());
        bytes[at + 24..at + 32].copy_from_slice(&address.to_le_bytes());
        bytes[at + 32..at + 40].copy_from_slice(&file.to_le_bytes());
        bytes[at + 40..at + 48].copy_from_slice(&memory.to_le_bytes());
    }
    bytes.extend_from_slice(body);
    bytes
}

/// A note of `name`, `kind` and `descriptor`.
fn note(name: &[u8], kind: u32, descriptor: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&(name.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(descriptor.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&kind.to_le_bytes());
    bytes.extend_from_slice(name);
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes.extend_from_slice(descriptor);
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes
}

#[test]
fn reads_segments_and_the_entry() {
    // Xen's note first, then ours, as the kernel has them.
    let mut notes = note(b"Xen\0", 18, &0x20_0000u32.to_le_bytes());
    notes.extend(note(NOTE_NAME, NOTE_ENTRY, &0x20_1234u64.to_le_bytes()));
    let mut body = vec![0xAA; 0x100];
    let notes_offset = 0x200 + body.len() as u64;
    body.extend_from_slice(&notes);
    let bytes = image(
        &[
            (PT_LOAD, 0x200, 0x20_0000, 0x100, 0x3000),
            (
                PT_NOTE,
                notes_offset,
                0,
                notes.len() as u64,
                notes.len() as u64,
            ),
            // Of another type: passed over.
            (6, 0, 0, 0, 0),
        ],
        &body,
    );
    assert_eq!(
        parse(&bytes),
        Ok(Image {
            segments: vec![Segment {
                address: 0x20_0000,
                file: 0x200..0x300,
                memory_size: 0x3000,
            }],
            entry: 0x20_1234,
        })
    );
}

#[test]
fn needs_the_entry_note() {
    for notes in [
        note(b"Xen\0", 18, &[0; 4]),
        // Ours, but of another type, or descriptor size.
        note(NOTE_NAME, 2, &[0; 8]),
        note(NOTE_NAME, NOTE_ENTRY, &[0; 4]),
        // Cut short.
        note(NOTE_NAME, NOTE_ENTRY, &[0; 8])[..20].to_vec(),
    ] {
        let bytes = image(
            &[(PT_NOTE, 0x200, 0, notes.len() as u64, notes.len() as u64)],
            &notes,
        );
        assert_eq!(
            parse(&bytes),
            Err(
                "the kernel image has no 64-bit entry (no BaseKernel note): is it base-kernel's, and up to date?"
            )
        );
    }
}

#[test]
fn refuses_what_is_not_a_kernel() {
    let good = image(&[], &[]);
    assert_eq!(parse(b"MZ"), Err("the kernel image is not an ELF file"));
    let not = "the kernel image is not a 64-bit x86 executable";
    for (offset, value) in [(4, 1), (5, 2), (16, 3), (18, 40)] {
        let mut bytes = good.clone();
        bytes[offset] = value;
        assert_eq!(parse(&bytes), Err(not), "{offset}");
    }
    let malformed = Err("the kernel image is malformed");
    // Headers too small, cut short, or a segment beyond the file, larger in the file than in memory, or whose end overflows.
    let mut small = good.clone();
    small[0x36] = 32;
    assert_eq!(parse(&small), malformed);
    assert_eq!(parse(&good[..0x24]), malformed);
    assert_eq!(parse(&good[..0x30]), malformed);
    assert_eq!(parse(&good[..0x37]), malformed);
    assert_eq!(parse(&good[..0x39]), malformed);
    let mut missing = good.clone();
    missing[0x38] = 1;
    assert_eq!(parse(&missing[..0x40]), malformed);
    for header in [
        (PT_LOAD, 0x200, 0, 0x100, 0x100),
        (PT_LOAD, 0x100, 0, 0x100, 0x80),
        (PT_LOAD, u64::MAX, 0, 2, 2),
    ] {
        assert_eq!(parse(&image(&[header], &[])), malformed, "{header:?}");
    }
    let mut far = image(&[(PT_LOAD, 0, 0, 0, 0)], &[]);
    far[0x20..0x28].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(parse(&far), malformed);
    // Each field of a header cut short.
    let whole = image(&[(PT_LOAD, 0, 0, 0, 0)], &[]);
    for end in [0x42, 0x4A, 0x5A, 0x62, 0x6A] {
        let mut cut = whole[..end].to_vec();
        cut[0x38] = 1;
        assert_eq!(parse(&cut), malformed, "{end:#x}");
    }
}

#[test]
fn merges_pages() {
    let segment = |address, memory_size| Segment {
        address,
        file: 0..0,
        memory_size,
    };
    let image = Image {
        segments: vec![
            segment(0x20_3000, 0x800),
            // Sharing its page with the one before.
            segment(0x20_3900, 0x1000),
            segment(0x20_0000, 0x2000),
            // Empty: no pages.
            segment(0x40_0000, 0),
            segment(0x30_0010, 0x10),
        ],
        entry: 0,
    };
    assert_eq!(
        image.pages(0x1000),
        [
            0x20_0000..0x20_2000,
            0x20_3000..0x20_5000,
            0x30_0000..0x30_1000
        ]
    );
}
