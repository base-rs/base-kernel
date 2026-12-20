// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The device's descriptor, which `DESCRIBE_DEVICE` has it write (Linux's `struct gve_device_descriptor`): 40 bytes, big-endian, then its options, each an 8-byte header, its ID, its length and the features it requires, then that many bytes. Options name the queue formats the device has; GQI with queue page lists (GQI_QPL), which the driver uses, is the one Linux uses when the device names no other, and the driver uses it with any of GQI's, as Linux's elder drivers and others did, refusing only a device with DQO's queues alone.

use crate::{Error, PAGE};
use alloc::vec::Vec;

/// The descriptor's length before its options.
const LENGTH: usize = 40;

/// The options naming queue formats: GQI with raw addressing, in its older form and its own; DQO with raw addressing; DQO with queue page lists; and GQI with queue page lists, which the driver uses.
const RAW_ADDRESSING: u16 = 0x1;
const GQI_RDA: u16 = 0x2;
const GQI_QPL: u16 = 0x3;
const DQO_RDA: u16 = 0x4;
const DQO_QPL: u16 = 0x7;

/// The device, as the driver uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    /// The most pages all queue page lists together may have.
    pub registered_pages: u64,
    /// Each transmit and receive queue's descriptors, powers of two.
    pub transmit_entries: u16,
    pub receive_entries: u16,
    /// The queue pairs the device would have, or 0 for no preference.
    pub default_queues: u16,
    pub mtu: u16,
    /// The counters it counts completions in.
    pub counters: u16,
    /// The pages of each transmit queue's page list.
    pub transmit_pages: u16,
    pub mac: [u8; 6],
    /// The IDs of the options it gave, to say what it offered.
    pub options: Vec<u16>,
}

/// The big-endian integer at `offset` of `bytes`, which the caller has checked are long enough.
fn be16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([bytes[offset], bytes[offset + 1]])
}

/// Parse the descriptor in `bytes`, a page, and check that the driver can use the device.
pub(crate) fn parse(bytes: &[u8]) -> Result<Description, Error> {
    let total = usize::from(be16(bytes, 32));
    if !(LENGTH..=PAGE).contains(&total) {
        return Err(Error::Unusable(
            "the device's descriptor has a length out of range",
        ));
    }
    let bytes = &bytes[..total];
    let mut offered = [false; 5];
    let mut options = Vec::new();
    let mut offset = LENGTH;
    for _ in 0..be16(bytes, 30) {
        let length = bytes
            .get(offset..offset + 8)
            .map(|header| usize::from(be16(header, 2)))
            .filter(|length| offset + 8 + length <= total)
            .ok_or(Error::Unusable(
                "the device's options run past its descriptor",
            ))?;
        let id = be16(bytes, offset);
        options.push(id);
        let format = [RAW_ADDRESSING, GQI_RDA, GQI_QPL, DQO_RDA, DQO_QPL]
            .iter()
            .position(|&format| format == id);
        if let Some(format) = format {
            offered[format] = true;
        }
        offset += 8 + length;
    }
    // GQI_QPL, with any of GQI's formats, or none named; not with DQO's alone.
    let [raw, gqi_rda, gqi_qpl, dqo_rda, dqo_qpl] = offered;
    if (dqo_rda || dqo_qpl) && !(raw || gqi_rda || gqi_qpl) {
        return Err(Error::Unusable(
            "the device has DQO's queues alone, as machines from C3 on do, and not GQI's, which alone the driver has",
        ));
    }
    let description = Description {
        registered_pages: u64::from_be_bytes(bytes[0..8].try_into().expect("8 bytes")),
        transmit_entries: be16(bytes, 10),
        // No more receive descriptors than the pages a receive queue's list may have, if the device says (Linux's `rx_data_slot_cnt`).
        receive_entries: match be16(bytes, 22) {
            0 => be16(bytes, 12),
            pages => be16(bytes, 12).min(pages),
        },
        default_queues: be16(bytes, 14),
        mtu: be16(bytes, 16),
        counters: be16(bytes, 18),
        transmit_pages: be16(bytes, 20),
        mac: bytes[24..30].try_into().expect("6 bytes"),
        options,
    };
    // Rings' indices wrap at their size; and a transmit queue needs pages for its frames.
    let ring = |size: u16| size >= 2 && size.is_power_of_two();
    if !ring(description.transmit_entries) || !ring(description.receive_entries) {
        return Err(Error::Unusable(
            "the device's rings are not powers of two of 2 or more",
        ));
    }
    if description.transmit_pages == 0 {
        return Err(Error::Unusable("the device gives transmit queues no pages"));
    }
    if description.counters == 0 {
        return Err(Error::Unusable(
            "the device has no counters for transmit queues",
        ));
    }
    Ok(description)
}
