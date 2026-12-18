// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A FAT32 file system (Microsoft's FAT specification, 1.03), written whole, for the EFI system partition: files and the directories their paths imply, each in consecutive clusters, with long names (VFAT) for names that are not plain 8.3 ones. Clusters are one sector, so that a small partition has the 65,525 clusters FAT32 needs. Every date is the FAT epoch, 1980-01-01, so that the same files make the same volume.
//!
//! What it writes is a list of pieces and their offsets within the partition: the boot sectors and their backups, the used part of each FAT, the directories and the files; the rest is zero, and need not be written, so that a disk image stays sparse.

use crate::SECTOR;

/// Sectors before the first FAT: the boot sector (0), FSInfo (1), and their backups (6, 7).
const RESERVED: u64 = 32;
const FATS: u64 = 2;
const ROOT: u32 = 2;
/// The fewest clusters FAT32 may have: fewer, and it is FAT16 by definition.
const MINIMUM_CLUSTERS: u64 = 65_525;
const ENTRY: usize = 32;
const DIRECTORY: u8 = 0x10;
const ARCHIVE: u8 = 0x20;
const VOLUME: u8 = 0x08;
const LONG_NAME: u8 = 0x0F;
const LABEL: &[u8; 11] = b"BASE-KERNEL";
/// The FAT epoch, 1980-01-01, as a FAT date.
const DATE: u16 = (1 << 5) | 1;
const END_OF_CHAIN: u32 = 0x0FFF_FFFF;

/// A file to write, at a path of names separated by `/`.
pub struct File<'a> {
    pub path: &'a str,
    pub bytes: &'a [u8],
}

#[derive(Default)]
struct Directory {
    /// Each entry's name, and what it is.
    entries: Vec<(String, Node)>,
    cluster: u32,
}

enum Node {
    Directory(Directory),
    File { bytes: Vec<u8>, cluster: u32 },
}

/// Clusters for `bytes` bytes.
fn clusters(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(SECTOR)
}

/// A name as 8.3, if it is one already: uppercase letters, digits and the punctuation 8.3 allows, one to eight before a dot and at most three after.
fn short_name(name: &str) -> Option<[u8; 11]> {
    let (base, extension) = name.split_once('.').unwrap_or((name, ""));
    let valid = |part: &str, length: usize| {
        part.len() <= length
            && part.bytes().all(|byte| {
                byte.is_ascii_uppercase()
                    || byte.is_ascii_digit()
                    || b"!#$%&'()-@^_`{}~".contains(&byte)
            })
    };
    if base.is_empty() || !valid(base, 8) || !valid(extension, 3) {
        return None;
    }
    let mut short = [b' '; 11];
    short[..base.len()].copy_from_slice(base.as_bytes());
    short[8..8 + extension.len()].copy_from_slice(extension.as_bytes());
    Some(short)
}

/// An alias for a long name, unique among `taken`: its first six letters or digits, uppercase, and `~1`, `~2` and so on.
fn alias(name: &str, taken: &[[u8; 11]]) -> [u8; 11] {
    let stem: Vec<u8> = name
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|byte| byte.to_ascii_uppercase())
        .take(6)
        .collect();
    (1..)
        .map(|number: u32| {
            let suffix = format!("~{number}");
            let mut short = [b' '; 11];
            let stem = &stem[..stem.len().min(8 - suffix.len())];
            short[..stem.len()].copy_from_slice(stem);
            short[stem.len()..stem.len() + suffix.len()].copy_from_slice(suffix.as_bytes());
            short
        })
        .find(|short| !taken.contains(short))
        .expect("an unused alias")
}

/// The checksum of a short name, which its long name's entries carry.
fn checksum(short: &[u8; 11]) -> u8 {
    short
        .iter()
        .fold(0u8, |sum, &byte| sum.rotate_right(1).wrapping_add(byte))
}

/// A short entry: its name, attributes, first cluster and size.
fn entry(short: &[u8; 11], attributes: u8, cluster: u32, size: u32) -> [u8; ENTRY] {
    let mut entry = [0; ENTRY];
    entry[..11].copy_from_slice(short);
    entry[11] = attributes;
    // Created, accessed and written on the epoch.
    for offset in [16, 18, 24] {
        entry[offset..offset + 2].copy_from_slice(&DATE.to_le_bytes());
    }
    entry[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    entry[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    entry[28..32].copy_from_slice(&size.to_le_bytes());
    entry
}

/// The entries of `name`, long ones before the short one, which is `short`.
fn named(
    name: &str,
    short: &[u8; 11],
    attributes: u8,
    cluster: u32,
    size: u32,
) -> Vec<[u8; ENTRY]> {
    let mut entries = Vec::new();
    if short_name(name) != Some(*short) {
        // Thirteen UTF-16 units each, after a NUL padded with 0xFFFF; the last first, its order marked.
        let mut units: Vec<u16> = name.encode_utf16().collect();
        if !units.len().is_multiple_of(13) {
            units.push(0);
        }
        units.resize(units.len().next_multiple_of(13), 0xFFFF);
        let pieces = units.len() / 13;
        for (index, piece) in units.chunks(13).enumerate().rev() {
            let mut long = [0; ENTRY];
            long[0] = (index + 1) as u8 | if index + 1 == pieces { 0x40 } else { 0 };
            long[11] = LONG_NAME;
            long[13] = checksum(short);
            for (unit, &offset) in piece
                .iter()
                .zip(&[1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30])
            {
                long[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
            }
            entries.push(long);
        }
    }
    entries.push(entry(short, attributes, cluster, size));
    entries
}

impl Directory {
    fn add(&mut self, path: &str, bytes: &[u8]) -> Result<(), &'static str> {
        let (name, rest) = path
            .split_once('/')
            .map_or((path, None), |(name, rest)| (name, Some(rest)));
        if name.is_empty() || name.len() > 255 || name == "." || name == ".." {
            return Err("a file's path has an empty or reserved name");
        }
        let existing = self
            .entries
            .iter_mut()
            .find(|(other, _)| other.eq_ignore_ascii_case(name));
        match (existing, rest) {
            (None, None) => self.entries.push((
                name.into(),
                Node::File {
                    bytes: bytes.to_vec(),
                    cluster: 0,
                },
            )),
            (None, Some(rest)) => {
                let mut directory = Directory::default();
                directory.add(rest, bytes)?;
                self.entries.push((name.into(), Node::Directory(directory)));
            }
            (Some((_, Node::Directory(directory))), Some(rest)) => directory.add(rest, bytes)?,
            _ => return Err("two files have the same path, or a file's is another's directory"),
        }
        Ok(())
    }

    /// The entries this directory holds: `.` and `..` unless it is the root, which holds the volume's label instead, then each entry's.
    fn table(&self, parent: u32, root: bool) -> Vec<[u8; ENTRY]> {
        let mut table = if root {
            vec![entry(LABEL, VOLUME, 0, 0)]
        } else {
            vec![
                entry(b".          ", DIRECTORY, self.cluster, 0),
                // The root's cluster is written as 0 here.
                entry(
                    b"..         ",
                    DIRECTORY,
                    if parent == ROOT { 0 } else { parent },
                    0,
                ),
            ]
        };
        // The plain 8.3 names first, so that no alias takes one that comes later.
        let mut taken: Vec<[u8; 11]> = self
            .entries
            .iter()
            .filter_map(|(name, _)| short_name(name))
            .collect();
        for (name, node) in &self.entries {
            let short = short_name(name).unwrap_or_else(|| {
                let short = alias(name, &taken);
                taken.push(short);
                short
            });
            table.extend(match node {
                Node::Directory(directory) => named(name, &short, DIRECTORY, directory.cluster, 0),
                Node::File { bytes, cluster } => {
                    named(name, &short, ARCHIVE, *cluster, bytes.len() as u32)
                }
            });
        }
        table
    }

    /// Give this directory, then each entry, its clusters, from `next` on; returns the next free cluster.
    fn allocate(&mut self, next: u32, root: bool) -> u32 {
        self.cluster = next;
        let size = self.table(0, root).len() * ENTRY;
        let mut next = next + clusters(size) as u32;
        for (_, node) in &mut self.entries {
            match node {
                Node::Directory(directory) => next = directory.allocate(next, false),
                Node::File { bytes, cluster } => {
                    let count = clusters(bytes.len()) as u32;
                    *cluster = if count == 0 { 0 } else { next };
                    next += count;
                }
            }
        }
        next
    }

    /// Each allocation, its first cluster and bytes; and this directory's parent for `..`.
    fn contents(&self, parent: u32, root: bool, out: &mut Vec<(u32, Vec<u8>)>) {
        out.push((self.cluster, self.table(parent, root).concat()));
        for (_, node) in &self.entries {
            match node {
                Node::Directory(directory) => directory.contents(self.cluster, false, out),
                Node::File { bytes, cluster } if !bytes.is_empty() => {
                    out.push((*cluster, bytes.clone()))
                }
                Node::File { .. } => {}
            }
        }
    }
}

/// The FAT's size, in sectors, for a volume of `sectors`, as the specification computes it.
fn fat_sectors(sectors: u64) -> u64 {
    let per = (256 + FATS) / 2;
    (sectors - RESERVED).div_ceil(per)
}

/// The tree of `files`, with their clusters given.
fn tree(files: &[File<'_>]) -> Result<(Directory, u32), &'static str> {
    let mut root = Directory::default();
    for file in files {
        root.add(file.path, file.bytes)?;
    }
    let next = root.allocate(ROOT, true);
    Ok((root, next))
}

/// The clusters a volume of `sectors` has, after its reserved sectors and FATs.
fn clusters_in(sectors: u64) -> u64 {
    sectors.saturating_sub(RESERVED + FATS * fat_sectors(sectors.max(RESERVED)))
}

/// The fewest sectors, a whole number of mebibytes, that a volume holding `files` needs: room for their clusters, and at least FAT32's fewest clusters.
pub fn minimum_sectors(files: &[File<'_>]) -> Result<u64, &'static str> {
    let (_, next) = tree(files)?;
    let needed = u64::from(next - ROOT).max(MINIMUM_CLUSTERS);
    let mebibyte = (1 << 20) / SECTOR;
    let mut sectors = (RESERVED + needed).next_multiple_of(mebibyte);
    while clusters_in(sectors) < needed {
        sectors += mebibyte;
    }
    Ok(sectors)
}

/// The volume of `sectors` sectors holding `files`, `hidden` sectors into its disk, as pieces and their offsets in bytes within it.
pub fn volume(
    files: &[File<'_>],
    sectors: u64,
    hidden: u64,
) -> Result<Vec<(u64, Vec<u8>)>, &'static str> {
    let (root, next) = tree(files)?;
    let fat = fat_sectors(sectors.max(RESERVED));
    let clusters = clusters_in(sectors).min(u64::from(END_OF_CHAIN) - 2);
    let used = u64::from(next - ROOT);
    if clusters < MINIMUM_CLUSTERS || used > clusters {
        return Err("the partition is too small for FAT32 and the files");
    }
    let mut allocations = Vec::new();
    root.contents(ROOT, true, &mut allocations);
    // Each allocation's chain of consecutive clusters, ended.
    let mut table = vec![0x0FFF_FFF8u32, END_OF_CHAIN];
    table.resize(next as usize, 0);
    for (first, bytes) in &allocations {
        let last = first + clusters_of(bytes) - 1;
        for cluster in *first..last {
            table[cluster as usize] = cluster + 1;
        }
        table[last as usize] = END_OF_CHAIN;
    }
    let table: Vec<u8> = table.iter().flat_map(|entry| entry.to_le_bytes()).collect();
    let boot = boot_sector(sectors, hidden, fat);
    let information = fs_information(clusters - used, next);
    let data = (RESERVED + FATS * fat) * SECTOR;
    let mut pieces = vec![
        (0, boot.clone()),
        (SECTOR, information.clone()),
        (6 * SECTOR, boot),
        (7 * SECTOR, information),
    ];
    for copy in 0..FATS {
        pieces.push(((RESERVED + copy * fat) * SECTOR, table.clone()));
    }
    for (first, bytes) in allocations {
        pieces.push((data + u64::from(first - ROOT) * SECTOR, bytes));
    }
    Ok(pieces)
}

fn clusters_of(bytes: &[u8]) -> u32 {
    clusters(bytes.len()) as u32
}

fn boot_sector(sectors: u64, hidden: u64, fat: u64) -> Vec<u8> {
    let mut boot = vec![0; SECTOR as usize];
    boot[..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    boot[3..11].copy_from_slice(b"BASEKRNL");
    boot[11..13].copy_from_slice(&(SECTOR as u16).to_le_bytes());
    boot[13] = 1;
    boot[14..16].copy_from_slice(&(RESERVED as u16).to_le_bytes());
    boot[16] = FATS as u8;
    boot[21] = 0xF8;
    boot[24..26].copy_from_slice(&63u16.to_le_bytes());
    boot[26..28].copy_from_slice(&255u16.to_le_bytes());
    boot[28..32].copy_from_slice(&(hidden as u32).to_le_bytes());
    boot[32..36].copy_from_slice(&(sectors as u32).to_le_bytes());
    boot[36..40].copy_from_slice(&(fat as u32).to_le_bytes());
    boot[44..48].copy_from_slice(&ROOT.to_le_bytes());
    boot[48..50].copy_from_slice(&1u16.to_le_bytes());
    boot[50..52].copy_from_slice(&6u16.to_le_bytes());
    boot[64] = 0x80;
    boot[66] = 0x29;
    boot[67..71].copy_from_slice(&0x6261_7365u32.to_le_bytes());
    boot[71..82].copy_from_slice(LABEL);
    boot[82..90].copy_from_slice(b"FAT32   ");
    boot[510..512].copy_from_slice(&[0x55, 0xAA]);
    boot
}

/// FSInfo: how many clusters are free, and the first free one.
fn fs_information(free: u64, next: u32) -> Vec<u8> {
    let mut information = vec![0; SECTOR as usize];
    information[..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
    information[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
    information[488..492].copy_from_slice(&(free as u32).to_le_bytes());
    information[492..496].copy_from_slice(&next.to_le_bytes());
    information[508..512].copy_from_slice(&0xAA55_0000u32.to_le_bytes());
    information
}

#[cfg(test)]
mod tests;
