// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.

//! Tests of receive-side scaling (`Admin::configure_rss`), against the model of the device.

use crate::model::{Descriptor, Model};
use crate::{Error, Gvnic, Intervals, RssSizes, admin, restart, start};
use std::vec::Vec;
use std::{format, vec};

const KEY: [u8; 40] = {
    let mut key = [0; 40];
    let mut index = 0;
    while index < 40 {
        key[index] = index as u8 + 1;
        index += 1;
    }
    key
};

/// The option for the queue format `id`, with its feature bits.
fn format_option(id: u16, features: u32) -> (u16, Vec<u8>) {
    (id, features.to_be_bytes().to_vec())
}

/// The option with the sizes of the key and the table.
fn sizes_option(key: u16, entries: u16) -> (u16, Vec<u8>) {
    let mut option = vec![0; 4];
    option.extend(key.to_be_bytes());
    option.extend(entries.to_be_bytes());
    (0xE, option)
}

/// The feature bit that lets the driver configure receive-side scaling.
const FEATURE: u32 = 1 << 7;

/// A device with 4 queues of each kind.
fn device(options: Vec<(u16, Vec<u8>)>) -> Model {
    let descriptor = Descriptor {
        transmit_entries: 64,
        receive_entries: 64,
        options,
        ..Descriptor::default()
    };
    Model::new(4, 4, descriptor.bytes())
}

/// Set the device up with 9 MSI-X entries, which are enough for 4 queue pairs.
fn started(model: &Model, pairs: usize) -> Gvnic<Model> {
    let gvnic = start(model.clone(), 0, 9, pairs).expect("started");
    assert_eq!(gvnic.pairs.len(), pairs);
    gvnic
}

#[test]
fn assigns_the_buckets_to_the_queue_pairs_in_turn() {
    // With DQO queues, a device that gives no sizes has Linux's defaults.
    let model = device(vec![format_option(0x4, 0)]);
    let mut gvnic = started(&model, 3);
    assert_eq!(
        gvnic.description.rss,
        Some(RssSizes {
            key: 40,
            table: 128
        })
    );
    assert_eq!(model.state().rss, None);
    gvnic.admin.configure_rss(&KEY, 128).unwrap();
    let table: Vec<u32> = (0..128).map(|entry| entry % 3).collect();
    // TCP and UDP over IPv4 and IPv6, with the Toeplitz hash.
    let expected = Some((0b1101_0010, 1, KEY.to_vec(), table));
    assert_eq!(model.state().rss, expected);

    // A reset clears the configuration. The new admin queue can set it again.
    let description = gvnic.description.clone();
    drop(gvnic);
    let mut gvnic =
        restart(model.clone(), 0, 9, 3, Intervals::default(), &description).expect("restarted");
    assert_eq!(model.state().rss, None);
    gvnic.admin.configure_rss(&KEY, 128).unwrap();
    assert_eq!(model.state().rss, expected);
}

#[test]
fn repeats_the_buckets_in_a_larger_table() {
    let model = device(vec![format_option(0x4, FEATURE), sizes_option(40, 256)]);
    let mut gvnic = started(&model, 3);
    assert_eq!(
        gvnic.description.rss,
        Some(RssSizes {
            key: 40,
            table: 256
        })
    );
    gvnic.admin.configure_rss(&KEY, 128).unwrap();
    let table = model.state().rss.clone().unwrap().3;
    // Entry 128 is bucket 0 again, so it has bucket 0's queue pair.
    assert_eq!(table.len(), 256);
    assert_eq!((table[127], table[128]), (1, 0));
    assert_eq!(table[..128], table[128..]);
}

#[test]
fn uses_the_devices_sizes_if_its_queue_format_has_the_feature() {
    let rss = |options| started(&device(options), 1).description.rss;
    let sizes = || sizes_option(40, 512);
    assert_eq!(
        rss(vec![format_option(0x4, FEATURE), sizes()]),
        Some(RssSizes {
            key: 40,
            table: 512
        })
    );
    assert_eq!(
        rss(vec![sizes(), format_option(0x3, FEATURE)]),
        Some(RssSizes {
            key: 40,
            table: 512
        })
    );
    // The feature must be on the format that the driver chooses. Without it, DQO has the default sizes and GQI has none.
    assert_eq!(
        rss(vec![
            format_option(0x3, FEATURE),
            format_option(0x4, !FEATURE),
            sizes()
        ]),
        Some(RssSizes {
            key: 40,
            table: 128
        })
    );
    assert_eq!(rss(vec![format_option(0x3, !FEATURE), sizes()]), None);
    assert_eq!(rss(vec![format_option(0x2, FEATURE), sizes()]), None);
    // Older devices give no feature bits, and an option that is too short is ignored.
    assert_eq!(rss(vec![(0x3, vec![]), sizes()]), None);
    let short = (0xE, vec![0; 6]);
    assert_eq!(
        rss(vec![format_option(0x4, FEATURE), short]),
        Some(RssSizes {
            key: 40,
            table: 128
        })
    );
    // An option that requires a driver feature is ignored too.
    let model = device(vec![format_option(0x4, FEATURE), sizes()]);
    model.state().descriptor[40 + 12 + 7] = 1;
    assert_eq!(
        started(&model, 1).description.rss,
        Some(RssSizes {
            key: 40,
            table: 128
        })
    );
}

#[test]
fn refuses_unsupported_sizes() {
    // GQI queues, with no sizes.
    let mut gvnic = started(&device(vec![]), 1);
    assert_eq!(
        gvnic.admin.configure_rss(&KEY, 128),
        Err(Error::Unusable(
            "the device does not let the driver configure RSS"
        ))
    );
    // A key of another length, and tables that are empty, too small, or not a multiple of the buckets.
    for (key, entries) in [(52, 128), (40, 0), (40, 64), (40, 192)] {
        let model = device(vec![
            format_option(0x4, FEATURE),
            sizes_option(key, entries),
        ]);
        let mut gvnic = started(&model, 2);
        assert_eq!(
            gvnic.admin.configure_rss(&KEY, 128),
            Err(Error::Unusable(
                "the device's RSS key or table has an unsupported size"
            ))
        );
        assert_eq!(model.state().rss, None);
    }
}

#[test]
fn keeps_working_after_a_failure() {
    let model = device(vec![format_option(0x4, 0)]);
    let mut gvnic = started(&model, 2);
    model
        .state()
        .failures
        .insert(admin::CONFIGURE_RSS, 0xFFFF_FFF3);
    let error = gvnic.admin.configure_rss(&KEY, 128).unwrap_err();
    assert_eq!(
        format!("{error}"),
        "the device failed CONFIGURE_RSS, with status 0xfffffff3"
    );
    model.state().failures.clear();
    // Run out of memory for the key, and then for the table.
    for allowed in [0, 1] {
        model.state().allocations = Some(allowed);
        assert_eq!(gvnic.admin.configure_rss(&KEY, 128), Err(Error::NoMemory));
    }
    assert_eq!(model.state().rss, None);
    assert!(!model.state().reset);
    // The queues still work, and so does the admin queue.
    assert!(gvnic.pairs[1].transmitter().send(|_| Some(60)));
    model.state().allocations = None;
    gvnic.admin.configure_rss(&KEY, 128).unwrap();
}
