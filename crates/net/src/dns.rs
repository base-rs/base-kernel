// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! DNS messages (RFC 1035): a query for a name's IPv4 or IPv6 addresses, and the answer to it.
//!
//! A query asks for recursion and offers, by EDNS0 (RFC 6891), to receive answers of up to `PAYLOAD_LIMIT` bytes over UDP, as DNS Flag Day 2020 advises, so that answers fit unfragmented datagrams. An answer is taken only if it is one to the query (RFC 5452, section 4): with its ID, and its question, the name compared without regard to case. Its addresses are those of the name, or of the name a chain of aliases (CNAME records) in the answer leads to; a negative answer carries how long it may be remembered, from the zone's SOA record (RFC 2308).
//!
//! Answers come from the network and are not trusted: names are bounded in length and in the compression pointers followed, so that a loop of pointers cannot hold a reader, and every length is checked against the message.

use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub const PORT: u16 = 53;
pub const TYPE_A: u16 = 1;
pub const TYPE_AAAA: u16 = 28;
const TYPE_CNAME: u16 = 5;
const TYPE_SOA: u16 = 6;
const TYPE_OPT: u16 = 41;
const CLASS_IN: u16 = 1;
/// The largest answer offered to be received over UDP (EDNS0).
pub const PAYLOAD_LIMIT: u16 = 1232;
const HEADER_LENGTH: usize = 12;
/// The longest name, encoded, and label (RFC 1035, section 2.3.4).
const NAME_LIMIT: usize = 255;
const LABEL_LIMIT: usize = 63;
/// The most aliases a chain may pass through, and compression pointers a name may follow.
const CHAIN_LIMIT: usize = 8;
const POINTER_LIMIT: usize = 64;

/// The response codes this host tells apart (RFC 1035, section 4.1.1).
const NO_ERROR: u8 = 0;
const NAME_ERROR: u8 = 3;

/// `name` as a query compares it: in lowercase, without a final dot.
pub fn normalize(name: &str) -> Vec<u8> {
    let name = name.strip_suffix('.').unwrap_or(name);
    name.bytes().map(|byte| byte.to_ascii_lowercase()).collect()
}

/// Append `name`, such as `www.example.com` or `www.example.com.`, as labels, returning `None` if it has an empty label, one longer than 63 bytes, or is longer than 255 bytes encoded.
fn encode_name(name: &str, out: &mut Vec<u8>) -> Option<()> {
    let name = name.strip_suffix('.').unwrap_or(name);
    let start = out.len();
    for label in name.split('.') {
        if label.is_empty() || label.len() > LABEL_LIMIT {
            return None;
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    (out.len() - start <= NAME_LIMIT).then_some(())
}

/// A query with `id`, asking recursively for the addresses of `kind`, `TYPE_A` or `TYPE_AAAA`, of `name`; `None` if `name` cannot be a DNS name.
pub fn query(id: u16, name: &str, kind: u16) -> Option<Vec<u8>> {
    let mut message = Vec::with_capacity(HEADER_LENGTH + name.len() + 2 + 4 + 11);
    message.extend_from_slice(&id.to_be_bytes());
    // Recursion desired; one question, and one additional record, EDNS0's.
    message.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 1]);
    encode_name(name, &mut message)?;
    message.extend_from_slice(&kind.to_be_bytes());
    message.extend_from_slice(&CLASS_IN.to_be_bytes());
    // The OPT record: the root's name, the payload this host takes as its class, no extended flags.
    message.push(0);
    message.extend_from_slice(&TYPE_OPT.to_be_bytes());
    message.extend_from_slice(&PAYLOAD_LIMIT.to_be_bytes());
    message.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    Some(message)
}

/// What an answer to a query says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The name's addresses of the kind asked for, each with how long, in seconds, it may be remembered.
    Addresses(Vec<(IpAddr, u32)>),
    /// The name has no addresses of the kind asked for, or does not exist: remembered for so long, if the zone says.
    NoData(Option<u32>),
    NoSuchName(Option<u32>),
    /// The answer did not fit the datagram: it is to be asked for over TCP.
    Truncated,
    /// The server failed, or refused, with this response code.
    Failure(u8),
}

fn u16_at(message: &[u8], offset: usize) -> Option<u16> {
    message
        .get(offset..)
        .and_then(<[u8]>::first_chunk)
        .map(|bytes| u16::from_be_bytes(*bytes))
}

fn u32_at(message: &[u8], offset: usize) -> Option<u32> {
    message
        .get(offset..)
        .and_then(<[u8]>::first_chunk)
        .map(|bytes| u32::from_be_bytes(*bytes))
}

/// The name at `offset` in `message`, normalized as `normalize` makes them, and where what follows it begins; `None` if it is malformed, too long, or follows too many compression pointers.
fn read_name(message: &[u8], mut offset: usize) -> Option<(Vec<u8>, usize)> {
    let mut name = Vec::new();
    let mut end = None;
    let mut pointers = 0;
    loop {
        let length = *message.get(offset)?;
        match length >> 6 {
            0 if length == 0 => break,
            0 => {
                let label = message.get(offset + 1..offset + 1 + usize::from(length))?;
                if !name.is_empty() {
                    name.push(b'.');
                }
                name.extend(label.iter().map(u8::to_ascii_lowercase));
                if name.len() >= NAME_LIMIT {
                    return None;
                }
                offset += 1 + usize::from(length);
            }
            // A pointer to an earlier occurrence (RFC 1035, section 4.1.4).
            3 => {
                pointers += 1;
                if pointers > POINTER_LIMIT {
                    return None;
                }
                end.get_or_insert(offset + 2);
                offset = usize::from(u16_at(message, offset)? & 0x3FFF);
            }
            // Extended label types, which are not used.
            _ => return None,
        }
    }
    Some((name, end.unwrap_or(offset + 1)))
}

/// A resource record's owner, type and class, time to live, and data.
struct Record<'a> {
    owner: Vec<u8>,
    kind: u16,
    class: u16,
    ttl: u32,
    data: &'a [u8],
    /// Where its data begins in the message, for names within it.
    data_offset: usize,
}

/// The record at `offset`, and where the next begins.
fn read_record(message: &[u8], offset: usize) -> Option<(Record<'_>, usize)> {
    let (owner, offset) = read_name(message, offset)?;
    let kind = u16_at(message, offset)?;
    let class = u16_at(message, offset + 2)?;
    let ttl = u32_at(message, offset + 4)?;
    let length = usize::from(u16_at(message, offset + 8)?);
    let data_offset = offset + 10;
    let data = message.get(data_offset..data_offset + length)?;
    Some((
        Record {
            owner,
            kind,
            class,
            ttl,
            data,
            data_offset,
        },
        data_offset + length,
    ))
}

/// How long a negative answer may be remembered, from the authority section's SOA record: the lesser of its time to live and its minimum field (RFC 2308, section 5).
fn negative_ttl(message: &[u8], record: &Record<'_>) -> Option<u32> {
    let (_, offset) = read_name(message, record.data_offset)?;
    let (_, offset) = read_name(message, offset)?;
    // The serial, refresh, retry and expire fields, then the minimum.
    let minimum = u32_at(message, offset + 16)?;
    (offset + 20 <= record.data_offset + record.data.len()).then_some(record.ttl.min(minimum))
}

/// The outcome of `message` as an answer to the query with `id` for the addresses of `kind` of `name`; `None` if it is malformed, or not an answer to that query.
pub fn parse(message: &[u8], id: u16, name: &str, kind: u16) -> Option<Outcome> {
    let header = message.first_chunk::<HEADER_LENGTH>()?;
    let flags = u16::from_be_bytes([header[2], header[3]]);
    let count = |index: usize| u16::from_be_bytes([header[index], header[index + 1]]);
    // A response, to a standard query, with one question.
    if u16::from_be_bytes([header[0], header[1]]) != id
        || flags & 0x8000 == 0
        || flags & 0x7800 != 0
        || count(4) != 1
    {
        return None;
    }
    let wanted = normalize(name);
    let (question, offset) = read_name(message, HEADER_LENGTH)?;
    if question != wanted
        || u16_at(message, offset)? != kind
        || u16_at(message, offset + 2)? != CLASS_IN
    {
        return None;
    }
    if flags & 0x0200 != 0 {
        return Some(Outcome::Truncated);
    }
    let code = (flags & 0x000F) as u8;
    let mut offset = offset + 4;
    let mut answers = Vec::new();
    for _ in 0..count(6) {
        let (record, next) = read_record(message, offset)?;
        answers.push(record);
        offset = next;
    }
    let mut negative = None;
    for _ in 0..count(8) {
        let (record, next) = read_record(message, offset)?;
        if record.kind == TYPE_SOA && record.class == CLASS_IN {
            negative = negative_ttl(message, &record);
        }
        offset = next;
    }
    match code {
        NO_ERROR => {}
        NAME_ERROR => return Some(Outcome::NoSuchName(negative)),
        code => return Some(Outcome::Failure(code)),
    }
    // Follow the aliases from the name asked for, to the name whose addresses answer it.
    let mut owner = wanted;
    for _ in 0..CHAIN_LIMIT {
        let alias = answers.iter().find(|record| {
            record.kind == TYPE_CNAME && record.class == CLASS_IN && record.owner == owner
        });
        match alias.and_then(|record| read_name(message, record.data_offset)) {
            Some((target, _)) => owner = target,
            None => break,
        }
    }
    let addresses: Vec<_> = answers
        .iter()
        .filter(|record| record.kind == kind && record.class == CLASS_IN && record.owner == owner)
        .filter_map(|record| {
            // Exactly an address's length, or no address.
            let address = match kind {
                TYPE_A => IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(record.data).ok()?)),
                _ => IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(record.data).ok()?)),
            };
            Some((address, record.ttl))
        })
        .collect();
    Some(if addresses.is_empty() {
        Outcome::NoData(negative)
    } else {
        Outcome::Addresses(addresses)
    })
}

#[cfg(test)]
mod tests;
