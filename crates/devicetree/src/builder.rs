// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A writer of flattened device trees, for the tests: the header, of version 17, compatible with 16; the memory reservation block after it, ending in an entry of zeros; the structure block's tokens, each name and value padded to 4 bytes; and the strings block, each property's name appended as it is written.

use crate::parse::{BEGIN_NODE, END, END_NODE, PROPERTY};
use std::vec::Vec;

/// The header's words, by index.
pub const TOTAL_SIZE: usize = 1;
pub const STRUCTURE_OFFSET: usize = 2;
pub const STRINGS_OFFSET: usize = 3;
pub const RESERVATIONS_OFFSET: usize = 4;
pub const VERSION: usize = 5;
pub const LAST_COMPATIBLE_VERSION: usize = 6;
pub const STRINGS_SIZE: usize = 8;
pub const STRUCTURE_SIZE: usize = 9;

/// A tree being written.
#[derive(Default)]
pub struct Builder {
    reservations: Vec<u8>,
    structure: Vec<u8>,
    strings: Vec<u8>,
}

impl Builder {
    /// Adds an entry to the memory reservation block.
    pub fn reserve(&mut self, address: u64, size: u64) -> &mut Self {
        self.reservations.extend(address.to_be_bytes());
        self.reservations.extend(size.to_be_bytes());
        self
    }

    /// Writes a word, such as a token, to the structure block.
    pub fn word(&mut self, word: u32) -> &mut Self {
        self.structure.extend(word.to_be_bytes());
        self
    }

    /// Writes `bytes` to the structure block, padded to 4.
    pub fn bytes(&mut self, bytes: &[u8]) -> &mut Self {
        self.structure.extend(bytes);
        self.structure
            .resize(self.structure.len().next_multiple_of(4), 0);
        self
    }

    /// Writes the node `name`, its properties and children, which `contents` writes.
    pub fn node(&mut self, name: &str, contents: impl FnOnce(&mut Self)) -> &mut Self {
        self.word(BEGIN_NODE)
            .bytes(&[name.as_bytes(), b"\0"].concat());
        contents(self);
        self.word(END_NODE)
    }

    /// Writes the property `name` of `value`.
    pub fn property(&mut self, name: &str, value: &[u8]) -> &mut Self {
        let offset = self.strings.len() as u32;
        self.strings.extend(name.as_bytes());
        self.strings.push(0);
        self.word(PROPERTY)
            .word(value.len() as u32)
            .word(offset)
            .bytes(value)
    }

    /// Writes the property `name` of no value, a flag.
    pub fn flag(&mut self, name: &str) -> &mut Self {
        self.property(name, &[])
    }

    /// Writes the property `name` of `cells`.
    pub fn cells(&mut self, name: &str, cells: &[u32]) -> &mut Self {
        let value: Vec<u8> = cells.iter().flat_map(|cell| cell.to_be_bytes()).collect();
        self.property(name, &value)
    }

    /// Writes the property `name` of the NUL-terminated `strings`.
    pub fn strings(&mut self, name: &str, strings: &[&str]) -> &mut Self {
        let value: Vec<u8> = strings
            .iter()
            .flat_map(|string| [string.as_bytes(), b"\0"].concat())
            .collect();
        self.property(name, &value)
    }

    /// Writes the property `name` of the one string `string`.
    pub fn string(&mut self, name: &str, string: &str) -> &mut Self {
        self.strings(name, &[string])
    }

    /// The tree, laid out as written: the header, the memory reservation block, the structure block and the strings block.
    pub fn build(&self) -> Vec<u8> {
        let reservations = self.reservations.len() + 16;
        let structure_offset = 40 + reservations;
        let strings_offset = structure_offset + self.structure.len();
        let total = strings_offset + self.strings.len();
        let header = [
            0xd00d_feed,
            total as u32,
            structure_offset as u32,
            strings_offset as u32,
            40,
            17,
            16,
            0,
            self.strings.len() as u32,
            self.structure.len() as u32,
        ];
        let mut tree: Vec<u8> = header.iter().flat_map(|word| word.to_be_bytes()).collect();
        tree.extend(&self.reservations);
        tree.extend([0; 16]);
        tree.extend(&self.structure);
        tree.extend(&self.strings);
        tree
    }
}

/// A tree whose root `contents` writes, with its end token.
pub fn tree(contents: impl FnOnce(&mut Builder)) -> Vec<u8> {
    let mut builder = Builder::default();
    builder.node("", contents).word(END);
    builder.build()
}

/// Sets the header's word at `index` of `tree` to `value`.
pub fn patch(tree: &mut [u8], index: usize, value: u32) {
    tree[index * 4..index * 4 + 4].copy_from_slice(&value.to_be_bytes());
}

/// The header's word at `index` of `tree`.
pub fn header(tree: &[u8], index: usize) -> u32 {
    u32::from_be_bytes(tree[index * 4..index * 4 + 4].try_into().unwrap())
}
