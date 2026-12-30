// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! The device's descriptor, which `DESCRIBE_DEVICE` has it write (Linux's `struct gve_device_descriptor`): 40 bytes, big-endian, then its options, each an 8-byte header, its ID, its length and the features it requires, then that many bytes. Options name the queue formats the device has. The driver uses DQO's with raw addressing (DQO_RDA), if the device names them, as Linux does first, and machines from C3 on have alone; or else GQI's with queue page lists (GQI_QPL), the one Linux uses when the device names no other, with any of GQI's, as Linux's elder drivers and others did; and refuses a device with DQO's queues with queue page lists alone.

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

/// The option that gives the sizes for receive-side scaling (Linux's `GVE_DEV_OPT_ID_RSS_CONFIG`).
const RSS_CONFIG: u16 = 0xE;
/// The feature bit, in a queue format's option, that says the driver may configure receive-side scaling (Linux's `GVE_SUP_RSS_CONFIG_MASK`).
const RSS_CONFIG_FEATURE: u32 = 1 << 7;
/// The sizes to use with DQO queues when the device does not give any, as Linux's driver does (`GVE_RSS_KEY_SIZE` and `GVE_RSS_INDIR_SIZE`).
const DQO_RSS: RssSizes = RssSizes {
    key: 40,
    table: 128,
};

/// The sizes of a device's configuration for receive-side scaling (RSS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RssSizes {
    /// The length of the hash key, in bytes.
    pub key: u16,
    /// How many entries the indirection table has.
    pub table: u16,
}

/// The queue formats the driver has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// GQI's, with queue page lists.
    Gqi,
    /// DQO's, with raw addressing.
    Dqo,
}

/// The device, as the driver uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    /// The queue format the driver uses.
    pub format: Format,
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
    /// The sizes for `Admin::configure_rss`, if the driver may configure receive-side scaling.
    pub rss: Option<RssSizes>,
    /// The IDs of the options it gave, to say what it offered.
    pub options: Vec<u16>,
}

/// The big-endian integer at `offset` of `bytes`, which the caller has checked are long enough.
fn be16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([bytes[offset], bytes[offset + 1]])
}

fn be32(bytes: &[u8], offset: usize) -> u32 {
    u32::from(be16(bytes, offset)) << 16 | u32::from(be16(bytes, offset + 2))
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
    // The feature bits of each format that the device offers.
    let mut offered = [None; 5];
    let mut rss = None;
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
            // Older devices leave the feature bits out.
            offered[format] = Some(match length {
                4.. => be32(bytes, offset + 8),
                _ => 0,
            });
        }
        // The sizes follow the option's feature bits. Skip the option if it requires a feature of the driver, as the driver has none.
        if id == RSS_CONFIG && length >= 8 && be32(bytes, offset + 4) == 0 {
            rss = Some(RssSizes {
                key: be16(bytes, offset + 12),
                table: be16(bytes, offset + 14),
            });
        }
        offset += 8 + length;
    }
    // DQO_RDA, named; or else GQI_QPL, with any of GQI's formats, or none named; not DQO with queue page lists alone.
    let [raw, gqi_rda, gqi_qpl, dqo_rda, dqo_qpl] = offered;
    let (format, features) = if let Some(features) = dqo_rda {
        (Format::Dqo, features)
    } else if dqo_qpl.is_some() && [raw, gqi_rda, gqi_qpl] == [None; 3] {
        return Err(Error::Unusable(
            "the device has DQO's queues with queue page lists alone, which the driver lacks",
        ));
    } else {
        (Format::Gqi, gqi_qpl.unwrap_or(0))
    };
    let gqi = format == Format::Gqi;
    let description = Description {
        format,
        registered_pages: u64::from_be_bytes(bytes[0..8].try_into().expect("8 bytes")),
        transmit_entries: be16(bytes, 10),
        // For GQI, no more receive descriptors than the pages a receive queue's list may have, if the device says (Linux's `rx_data_slot_cnt`).
        receive_entries: match be16(bytes, 22) {
            pages if gqi && pages > 0 => be16(bytes, 12).min(pages),
            _ => be16(bytes, 12),
        },
        default_queues: be16(bytes, 14),
        mtu: be16(bytes, 16),
        counters: be16(bytes, 18),
        transmit_pages: be16(bytes, 20),
        mac: bytes[24..30].try_into().expect("6 bytes"),
        rss: rss
            .filter(|_| features & RSS_CONFIG_FEATURE != 0)
            .or((!gqi).then_some(DQO_RSS)),
        options,
    };
    // Rings' indices wrap at their size; GQI's transmit queues need pages for their frames, and counters to count them in; and DQO's receive queues room for two batches of buffers, of which the device sees them.
    let ring = |size: u16| size >= 2 && size.is_power_of_two();
    if !ring(description.transmit_entries) || !ring(description.receive_entries) {
        return Err(Error::Unusable(
            "the device's rings are not powers of two of 2 or more",
        ));
    }
    if gqi && description.transmit_pages == 0 {
        return Err(Error::Unusable("the device gives transmit queues no pages"));
    }
    if gqi && description.counters == 0 {
        return Err(Error::Unusable(
            "the device has no counters for transmit queues",
        ));
    }
    if !gqi && description.receive_entries < 64 {
        return Err(Error::Unusable(
            "the device's receive queues are too small for DQO's batches of buffers",
        ));
    }
    // DQO's transmit ring frees only as far as the device reports, every 32 descriptors at most often.
    if !gqi && description.transmit_entries < 64 {
        return Err(Error::Unusable(
            "the device's transmit queues are too small for DQO's reports of their progress",
        ));
    }
    Ok(description)
}
