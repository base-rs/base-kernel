// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Reading a tree: its header, ten big-endian words; its memory reservation block, of 16-byte entries ending in one of zeros; its structure block, of tokens, each a big-endian word, with nodes' names and properties' values after theirs, padded to 4 bytes; and its strings block, of the properties' names. Every bound is checked, so that a malformed tree is refused rather than read beyond.

use crate::{DeviceTree, Error, Property, Record};
use alloc::vec::Vec;

/// The most bytes `DeviceTree::from_address` reads a tree of: 2 MiB, as Linux's arm64 boot protocol bounds a tree.
pub const MAXIMUM_SIZE: u32 = 2 << 20;

const MAGIC: u32 = 0xd00d_feed;
/// The header's length, version 17's.
const HEADER: usize = 40;
/// A memory reservation block's entry's length: an address and a size, of 64 bits each.
const RESERVATION: usize = 16;

/// The structure block's tokens.
pub(crate) const BEGIN_NODE: u32 = 1;
pub(crate) const END_NODE: u32 = 2;
pub(crate) const PROPERTY: u32 = 3;
pub(crate) const NOP: u32 = 4;
pub(crate) const END: u32 = 9;

impl<'a> DeviceTree<'a> {
    /// Checks and indexes the tree `bytes` begins with: its header, the bounds and alignment of its blocks, and its structure block's tokens. Bytes beyond the tree's `totalsize` are ignored.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, Error> {
        let header = bytes.first_chunk::<HEADER>().ok_or(Error::Truncated)?;
        let (words, _) = header.as_chunks::<4>();
        let word = |index: usize| u32::from_be_bytes(words[index]);
        let total = identify(words)?;
        let tree = bytes.get(..total as usize).ok_or(Error::Truncated)?;
        let version = word(5);
        if version < 16 || word(6) > 17 {
            return Err(Error::UnsupportedVersion);
        }
        let (structure_offset, strings_offset, reservations_offset) = (word(2), word(3), word(4));
        if !reservations_offset.is_multiple_of(8) || !structure_offset.is_multiple_of(4) {
            return Err(Error::Misaligned);
        }
        // Version 16's header has no structure block's size; its block may reach the tree's end.
        let structure_size = if version >= 17 {
            word(9)
        } else {
            total.saturating_sub(structure_offset)
        };
        let structure = block(tree, structure_offset, structure_size)?;
        let strings = block(tree, strings_offset, word(8))?;
        let reservations = tree
            .get(reservations_offset as usize..)
            .ok_or(Error::OutOfBounds)?;
        let count = reservations
            .as_chunks::<RESERVATION>()
            .0
            .iter()
            .position(|entry| *entry == [0; RESERVATION])
            .ok_or(Error::UnterminatedReservations)?;
        let mut parsed = DeviceTree {
            reservations: &reservations[..count * RESERVATION],
            nodes: Vec::new(),
            properties: Vec::new(),
            boot_cpu: word(7),
            total_size: total,
        };
        parsed.read_structure(structure, strings)?;
        Ok(parsed)
    }

    /// Reads the structure block's tokens into nodes and their properties, whose names are in `strings`.
    fn read_structure(&mut self, structure: &'a [u8], strings: &'a [u8]) -> Result<(), Error> {
        let mut cursor = Cursor {
            bytes: structure,
            offset: 0,
        };
        // The nodes begun and not yet ended, innermost last.
        let mut open: Vec<usize> = Vec::new();
        let mut closed = false;
        loop {
            match cursor.word()? {
                BEGIN_NODE if !closed => {
                    let name = cursor.name()?;
                    let properties = self.properties.len();
                    self.nodes.push(Record {
                        name,
                        parent: open.last().copied(),
                        end: 0,
                        properties: properties..properties,
                    });
                    open.push(self.nodes.len() - 1);
                }
                END_NODE => {
                    let index = open.pop().ok_or(Error::Structure)?;
                    self.nodes[index].end = self.nodes.len();
                    closed = open.is_empty();
                }
                PROPERTY => {
                    let index = *open.last().ok_or(Error::Structure)?;
                    let length = cursor.word()?;
                    let name_offset = cursor.word()?;
                    let value = cursor.take(length as usize)?;
                    let name = string(
                        strings
                            .get(name_offset as usize..)
                            .ok_or(Error::StringOutOfBounds)?,
                    )?;
                    // A node's properties precede its children's, so that they are contiguous.
                    let properties = &mut self.nodes[index].properties;
                    if properties.end != self.properties.len() {
                        return Err(Error::Structure);
                    }
                    properties.end += 1;
                    self.properties.push(Property { name, value });
                }
                NOP => {}
                END if closed => return Ok(()),
                BEGIN_NODE | END => return Err(Error::Structure),
                token => return Err(Error::UnknownToken(token)),
            }
        }
    }
}

impl DeviceTree<'static> {
    /// Reads the tree at physical (here, identity-mapped) `address`, as a boot protocol gives it: its header's first two words first, its magic number and its `totalsize`, at most `MAXIMUM_SIZE`, and then that many bytes.
    ///
    /// # Safety
    ///
    /// `address` is 0, or its first 8 bytes are readable; and, if they begin with the magic number, the `totalsize` bytes after `address` the next word gives are too, up to `MAXIMUM_SIZE`, and stay unchanged for as long as the tree is used.
    pub unsafe fn from_address(address: usize) -> Result<Self, Error> {
        if address == 0 {
            return Err(Error::NullAddress);
        }
        let start = core::ptr::with_exposed_provenance::<u8>(address);
        // SAFETY: the caller promises that the first 8 bytes at a non-zero `address` are readable.
        let prefix = unsafe { core::slice::from_raw_parts(start, 8) };
        let total = identify(prefix.as_chunks::<4>().0)?;
        if total > MAXIMUM_SIZE {
            return Err(Error::TooLarge);
        }
        // SAFETY: the caller promises that the `totalsize` bytes of a tree within `MAXIMUM_SIZE` are readable, and unchanged while it is used.
        DeviceTree::parse(unsafe { core::slice::from_raw_parts(start, total as usize) })
    }
}

/// The tree's size, the header's second word, if its first is the magic number.
fn identify(words: &[[u8; 4]]) -> Result<u32, Error> {
    if u32::from_be_bytes(words[0]) != MAGIC {
        return Err(Error::NotDeviceTree);
    }
    Ok(u32::from_be_bytes(words[1]))
}

/// The `size` bytes of `tree` from `offset`.
fn block(tree: &[u8], offset: u32, size: u32) -> Result<&[u8], Error> {
    tree.get(offset as usize..)
        .and_then(|rest| rest.get(..size as usize))
        .ok_or(Error::OutOfBounds)
}

/// The NUL-terminated name `bytes` begins with.
fn string(bytes: &[u8]) -> Result<&str, Error> {
    let length = bytes
        .iter()
        .position(|byte| *byte == 0)
        .ok_or(Error::UnterminatedString)?;
    core::str::from_utf8(&bytes[..length]).map_err(|_| Error::InvalidString)
}

/// A position in the structure block, always at a multiple of 4 bytes, perhaps beyond its end.
struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    /// The next `length` bytes, the cursor moving past them and their padding.
    fn take(&mut self, length: usize) -> Result<&'a [u8], Error> {
        let taken = self
            .bytes
            .get(self.offset..)
            .and_then(|rest| rest.get(..length))
            .ok_or(Error::UnexpectedEnd)?;
        self.offset = (self.offset + length + 3) & !3;
        Ok(taken)
    }

    /// The next big-endian word.
    fn word(&mut self) -> Result<u32, Error> {
        let taken = self.take(4)?;
        Ok(u32::from_be_bytes([taken[0], taken[1], taken[2], taken[3]]))
    }

    /// The next NUL-terminated name, the cursor moving past it, its NUL and its padding.
    fn name(&mut self) -> Result<&'a str, Error> {
        let name = string(self.bytes.get(self.offset..).unwrap_or_default())?;
        self.offset = (self.offset + name.len() + 4) & !3;
        Ok(name)
    }
}
