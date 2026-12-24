// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Parsing trees, refusing malformed ones, and walking their nodes and decoding their properties.

use crate::builder::{
    Builder, LAST_COMPATIBLE_VERSION, RESERVATIONS_OFFSET, STRINGS_OFFSET, STRINGS_SIZE,
    STRUCTURE_OFFSET, STRUCTURE_SIZE, TOTAL_SIZE, VERSION, header, patch, tree,
};
use crate::parse::{BEGIN_NODE, END, END_NODE, NOP, PROPERTY};
use crate::{DeviceTree, Error, Interrupt, InterruptKind, MAXIMUM_SIZE, Node, Region, Trigger};
use std::vec;
use std::vec::Vec;

/// The tree of `bytes`, which must parse.
fn parse(bytes: &[u8]) -> DeviceTree<'_> {
    DeviceTree::parse(bytes).expect("parsed")
}

/// Why the tree of `bytes` is refused, if it is.
fn refusal(bytes: &[u8]) -> Option<Error> {
    DeviceTree::parse(bytes).err()
}

/// A tree of the structure block `contents` writes, as it writes it.
fn structure(contents: impl FnOnce(&mut Builder)) -> Vec<u8> {
    let mut builder = Builder::default();
    contents(&mut builder);
    builder.build()
}

/// The names of `nodes`.
fn names<'t, 'a: 't>(nodes: impl Iterator<Item = Node<'t, 'a>>) -> Vec<&'a str> {
    nodes.map(Node::name).collect()
}

/// `tree` with its header's word at `index` set to `value`.
fn patched(tree: &[u8], index: usize, value: u32) -> Vec<u8> {
    let mut tree = tree.to_vec();
    patch(&mut tree, index, value);
    tree
}

#[test]
fn reads_an_empty_tree() {
    let bytes = tree(|_| {});
    let parsed = parse(&bytes);
    assert_eq!(parsed.root().name(), "");
    assert_eq!(parsed.nodes().count(), 1);
    assert_eq!(parsed.reservations().count(), 0);
    assert_eq!(parsed.boot_cpu(), 0);
    assert_eq!(parsed.total_size() as usize, bytes.len());
    assert!(parsed.root().parent().is_none());
    assert!(parsed.chosen().is_none());
    assert!(parsed.bootargs().is_none());
    assert!(parsed.stdout().is_none());
    assert!(parsed.rtc().is_none());
    assert!(parsed.timer().is_none());
    assert!(parsed.psci().is_none());
    assert!(parsed.interrupt_controller().is_none());
    assert!(parsed.console().is_none());
    assert_eq!(
        (
            parsed.memory(),
            parsed.reserved(),
            parsed.pci_hosts(),
            parsed.cpus()
        ),
        (vec![], vec![], vec![], vec![])
    );
    // Bytes beyond the tree's size are ignored.
    let mut longer = bytes.clone();
    longer.extend([0xff; 8]);
    assert_eq!(parse(&longer).nodes().count(), 1);
}

#[test]
fn reads_the_memory_reservation_block() {
    let mut builder = Builder::default();
    builder
        .reserve(0x4800_0000, 0x1000)
        .reserve(0, 0x10)
        .node("", |_| {})
        .word(END);
    let bytes = builder.build();
    let parsed = parse(&bytes);
    assert_eq!(
        parsed.reservations().collect::<Vec<_>>(),
        [
            Region {
                address: 0x4800_0000,
                size: 0x1000
            },
            Region {
                address: 0,
                size: 0x10
            }
        ]
    );
}

#[test]
fn refuses_a_short_or_unidentified_tree() {
    let bytes = tree(|_| {});
    assert_eq!(refusal(&bytes[..39]), Some(Error::Truncated));
    assert_eq!(refusal(&bytes[..bytes.len() - 1]), Some(Error::Truncated));
    assert_eq!(
        refusal(&patched(&bytes, 0, 0xfeed_d00d)),
        Some(Error::NotDeviceTree)
    );
}

#[test]
fn refuses_unsupported_versions() {
    let bytes = tree(|_| {});
    assert_eq!(
        refusal(&patched(&bytes, VERSION, 15)),
        Some(Error::UnsupportedVersion)
    );
    assert_eq!(
        refusal(&patched(&bytes, LAST_COMPATIBLE_VERSION, 18)),
        Some(Error::UnsupportedVersion)
    );
    // Version 16's header has no structure block's size: the block reaches the tree's end.
    let old = patched(&patched(&bytes, VERSION, 16), STRUCTURE_SIZE, 0);
    assert_eq!(parse(&old).nodes().count(), 1);
}

#[test]
fn refuses_misaligned_blocks() {
    let bytes = tree(|_| {});
    assert_eq!(
        refusal(&patched(&bytes, RESERVATIONS_OFFSET, 44)),
        Some(Error::Misaligned)
    );
    let structure_offset = header(&bytes, STRUCTURE_OFFSET);
    assert_eq!(
        refusal(&patched(&bytes, STRUCTURE_OFFSET, structure_offset + 2)),
        Some(Error::Misaligned)
    );
}

#[test]
fn refuses_blocks_beyond_the_tree() {
    let bytes = tree(|root| {
        root.string("model", "a");
    });
    let total = header(&bytes, TOTAL_SIZE);
    let beyond = total.next_multiple_of(8) + 8;
    assert_eq!(
        refusal(&patched(&bytes, STRUCTURE_OFFSET, beyond)),
        Some(Error::OutOfBounds)
    );
    assert_eq!(
        refusal(&patched(&bytes, STRUCTURE_SIZE, total)),
        Some(Error::OutOfBounds)
    );
    assert_eq!(
        refusal(&patched(&bytes, STRINGS_OFFSET, total + 1)),
        Some(Error::OutOfBounds)
    );
    assert_eq!(
        refusal(&patched(&bytes, STRINGS_SIZE, total)),
        Some(Error::OutOfBounds)
    );
    assert_eq!(
        refusal(&patched(&bytes, RESERVATIONS_OFFSET, beyond)),
        Some(Error::OutOfBounds)
    );
    // At the tree's end, where the memory reservation block has no room for its terminating entry.
    assert_eq!(
        refusal(&patched(&bytes, RESERVATIONS_OFFSET, total & !7)),
        Some(Error::UnterminatedReservations)
    );
}

#[test]
fn refuses_a_structure_block_ending_early() {
    // No end token.
    assert_eq!(
        refusal(&structure(|builder| {
            builder.node("", |_| {});
        })),
        Some(Error::UnexpectedEnd)
    );
    // A property's length, name and value, each cut off.
    assert_eq!(
        refusal(&structure(|builder| {
            builder.word(BEGIN_NODE).bytes(b"\0").word(PROPERTY);
        })),
        Some(Error::UnexpectedEnd)
    );
    assert_eq!(
        refusal(&structure(|builder| {
            builder.word(BEGIN_NODE).bytes(b"\0").word(PROPERTY).word(0);
        })),
        Some(Error::UnexpectedEnd)
    );
    assert_eq!(
        refusal(&structure(|builder| {
            builder
                .word(BEGIN_NODE)
                .bytes(b"\0")
                .word(PROPERTY)
                .word(100)
                .word(0)
                .word(END_NODE)
                .word(END);
        })),
        Some(Error::UnexpectedEnd)
    );
}

#[test]
fn refuses_malformed_names() {
    assert_eq!(
        refusal(&structure(|builder| {
            builder.word(BEGIN_NODE).bytes(b"abcd");
        })),
        Some(Error::UnterminatedString)
    );
    assert_eq!(
        refusal(&structure(|builder| {
            builder
                .word(BEGIN_NODE)
                .bytes(&[0xff, 0])
                .word(END_NODE)
                .word(END);
        })),
        Some(Error::InvalidString)
    );
    assert_eq!(
        refusal(&structure(|builder| {
            builder
                .word(BEGIN_NODE)
                .bytes(b"\0")
                .word(PROPERTY)
                .word(0)
                .word(1000)
                .word(END_NODE)
                .word(END);
        })),
        Some(Error::StringOutOfBounds)
    );
    // A property's name at the strings block's end, here an empty one.
    assert_eq!(
        refusal(&structure(|builder| {
            builder
                .word(BEGIN_NODE)
                .bytes(b"\0")
                .word(PROPERTY)
                .word(0)
                .word(0)
                .word(END_NODE)
                .word(END);
        })),
        Some(Error::UnterminatedString)
    );
    assert_eq!(
        refusal(&structure(|builder| {
            builder.word(7);
        })),
        Some(Error::UnknownToken(7))
    );
}

#[test]
fn refuses_tokens_out_of_order() {
    let refusals = [
        // A property outside any node.
        structure(|builder| {
            builder.flag("a").word(END);
        }),
        // A node's end without its beginning.
        structure(|builder| {
            builder.word(END_NODE);
        }),
        // A second root.
        structure(|builder| {
            builder.node("", |_| {}).node("", |_| {}).word(END);
        }),
        // The end before the root's.
        structure(|builder| {
            builder.word(BEGIN_NODE).bytes(b"\0").word(END);
        }),
        // The end without a root.
        structure(|builder| {
            builder.word(END);
        }),
        // A property after its node's children's.
        structure(|builder| {
            builder
                .node("", |root| {
                    root.node("a", |child| {
                        child.flag("x");
                    })
                    .flag("y");
                })
                .word(END);
        }),
    ];
    for bytes in refusals {
        assert_eq!(refusal(&bytes), Some(Error::Structure));
    }
}

#[test]
fn skips_nops() {
    let bytes = structure(|builder| {
        builder
            .word(NOP)
            .node("", |root| {
                root.word(NOP)
                    .flag("a")
                    .word(NOP)
                    .node("b", |_| {})
                    .word(NOP);
            })
            .word(NOP)
            .word(END);
    });
    let parsed = parse(&bytes);
    assert_eq!(names(parsed.nodes()), ["", "b"]);
    assert!(parsed.root().has_property("a"));
}

#[test]
fn reads_a_tree_at_its_address() {
    let bytes: &'static [u8] = tree(|root| {
        root.string("model", "linux,dummy-virt");
    })
    .leak();
    // SAFETY: the tree is leaked, and so readable for as long as the test runs.
    let parsed =
        unsafe { DeviceTree::from_address(bytes.as_ptr().expose_provenance()) }.expect("read");
    assert_eq!(
        parsed
            .root()
            .property("model")
            .and_then(|model| model.as_str()),
        Some("linux,dummy-virt")
    );
    // SAFETY: address 0 is refused before it is read.
    assert_eq!(
        unsafe { DeviceTree::from_address(0) }.err(),
        Some(Error::NullAddress)
    );
    let unidentified: &'static [u8] = patched(bytes, 0, 0).leak();
    // SAFETY: as above; only its first 8 bytes are read.
    assert_eq!(
        unsafe { DeviceTree::from_address(unidentified.as_ptr().expose_provenance()) }.err(),
        Some(Error::NotDeviceTree)
    );
    let large: &'static [u8] = patched(bytes, TOTAL_SIZE, MAXIMUM_SIZE + 1).leak();
    // SAFETY: as above; only its first 8 bytes are read.
    assert_eq!(
        unsafe { DeviceTree::from_address(large.as_ptr().expose_provenance()) }.err(),
        Some(Error::TooLarge)
    );
}

#[test]
fn decodes_properties() {
    let bytes = tree(|root| {
        root.cells("one", &[7])
            .cells("two", &[1, 2])
            .property("three", &[0; 3])
            .strings("list", &["a", "b"])
            .property("unterminated", b"abc")
            .property("invalid", b"\xff\0ok\0");
    });
    let parsed = parse(&bytes);
    let root = parsed.root();
    let property = |name| root.property(name).expect("property");
    assert_eq!(property("one").as_u32(), Some(7));
    assert_eq!(property("one").as_u64(), Some(7));
    assert_eq!(property("two").as_u32(), None);
    assert_eq!(property("two").as_u64(), Some(0x1_0000_0002));
    assert_eq!(property("two").cells().collect::<Vec<_>>(), [1, 2]);
    assert_eq!(property("three").as_u64(), None);
    assert_eq!(property("three").cells().count(), 0);
    assert_eq!(property("list").strings().collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(property("list").as_str(), Some("a"));
    assert_eq!(property("unterminated").as_str(), None);
    assert_eq!(property("invalid").strings().collect::<Vec<_>>(), ["ok"]);
    assert_eq!(
        names_of_properties(root),
        ["one", "two", "three", "list", "unterminated", "invalid"]
    );
    assert!(root.property("missing").is_none());
}

/// The names of `node`'s properties.
fn names_of_properties<'a>(node: Node<'_, 'a>) -> Vec<&'a str> {
    node.properties().map(|property| property.name).collect()
}

#[test]
fn finds_nodes_by_path_and_alias() {
    let bytes = tree(|root| {
        root.node("aliases", |aliases| {
            aliases
                .string("serial0", "/soc/uart@1000")
                .string("relative", "soc")
                .string("dangling", "/nowhere");
        })
        .node("soc", |soc| {
            soc.node("uart@1000", |uart| {
                uart.node("child", |_| {});
            })
            .node("uart@2000", |_| {})
            .node("other", |_| {});
        });
    });
    let parsed = parse(&bytes);
    let found = |path| parsed.find(path).map(Node::name);
    assert_eq!(found("/"), Some(""));
    assert_eq!(found("/soc"), Some("soc"));
    assert_eq!(found("//soc//uart@1000/"), Some("uart@1000"));
    assert_eq!(found("/soc/uart"), Some("uart@1000"));
    assert_eq!(found("/soc/uart@2000"), Some("uart@2000"));
    assert_eq!(found("/soc/uart@3000"), None);
    assert_eq!(found("serial0"), Some("uart@1000"));
    assert_eq!(found("serial0/child"), Some("child"));
    assert_eq!(found("relative"), None);
    assert_eq!(found("dangling"), None);
    assert_eq!(found("missing"), None);
    assert_eq!(parsed.alias("serial0"), Some("/soc/uart@1000"));
    let soc = parsed.find("/soc").expect("soc");
    assert_eq!(names(soc.children()), ["uart@1000", "uart@2000", "other"]);
    assert_eq!(
        soc.child("uart@2000").and_then(Node::unit_address),
        Some("2000")
    );
    assert_eq!(soc.unit_address(), None);
    assert_eq!(
        parsed
            .find("serial0")
            .and_then(Node::parent)
            .map(Node::name),
        Some("soc")
    );
    assert_eq!(names(parsed.root().children()), ["aliases", "soc"]);
    assert_eq!(parsed.nodes().count(), 7);
    // Without `/aliases`, no alias resolves.
    let bytes = tree(|_| {});
    assert!(parse(&bytes).find("serial0").is_none());
}

#[test]
fn finds_nodes_by_compatible_and_phandle() {
    let bytes = tree(|root| {
        root.node("a", |node| {
            node.strings("compatible", &["vendor,a", "generic"])
                .cells("phandle", &[5]);
        })
        .node("b", |node| {
            node.string("compatible", "generic")
                .cells("linux,phandle", &[6]);
        })
        .node("c", |_| {});
    });
    let parsed = parse(&bytes);
    assert_eq!(names(parsed.find_compatible("generic")), ["a", "b"]);
    assert_eq!(names(parsed.find_compatible("vendor,a")), ["a"]);
    assert_eq!(parsed.find_phandle(5).map(Node::name), Some("a"));
    assert_eq!(parsed.find_phandle(6).map(Node::name), Some("b"));
    assert!(parsed.find_phandle(7).is_none());
    let a = parsed.find("/a").expect("a");
    assert_eq!(a.compatible().collect::<Vec<_>>(), ["vendor,a", "generic"]);
    assert!(!a.is_compatible("vendor,b"));
}

#[test]
fn reads_status() {
    let bytes = tree(|root| {
        root.node("absent", |_| {})
            .node("okay", |node| {
                node.string("status", "okay");
            })
            .node("ok", |node| {
                node.string("status", "ok");
            })
            .node("disabled", |node| {
                node.string("status", "disabled");
            })
            .node("failed", |node| {
                node.string("status", "fail");
            })
            .node("malformed", |node| {
                node.cells("status", &[1]);
            });
    });
    let parsed = parse(&bytes);
    let enabled: Vec<_> = parsed.root().children().map(Node::is_enabled).collect();
    assert_eq!(enabled, [true, true, true, false, false, false]);
}

#[test]
fn decodes_reg_by_its_parents_cells() {
    let bytes = tree(|root| {
        // The root has neither `#address-cells` nor `#size-cells`: 2 and 1.
        root.node("default", |node| {
            node.cells("reg", &[0x1, 0x2000, 0x30]);
        })
        .node("narrow", |narrow| {
            narrow
                .cells("#address-cells", &[1])
                .cells("#size-cells", &[1]);
            narrow.node("two", |node| {
                node.cells("reg", &[0x1000, 0x10, 0x2000, 0x20]);
            });
            narrow.node("partial", |node| {
                node.cells("reg", &[0x1000, 0x10, 0x2000]);
            });
            narrow.node("empty", |node| {
                node.flag("reg");
            });
            narrow.node("none", |_| {});
        })
        .node("pci", |pci| {
            pci.cells("#address-cells", &[3]).cells("#size-cells", &[2]);
            pci.node("device", |node| {
                node.cells("reg", &[0, 0, 0, 0, 0]);
            });
        })
        .node("addressless", |parent| {
            parent
                .cells("#address-cells", &[1])
                .cells("#size-cells", &[0]);
            parent.node("cpu", |node| {
                node.cells("reg", &[3]);
            });
        })
        .node("cellless", |parent| {
            parent
                .cells("#address-cells", &[0])
                .cells("#size-cells", &[0]);
            parent.node("device", |node| {
                node.flag("reg");
            });
        });
    });
    let parsed = parse(&bytes);
    let reg = |path| {
        parsed
            .find(path)
            .expect("node")
            .reg()
            .map(|reg| reg.collect::<Vec<_>>())
    };
    assert_eq!(
        reg("/default"),
        Some(
            [Region {
                address: 0x1_0000_2000,
                size: 0x30
            }]
            .into()
        )
    );
    assert_eq!(
        reg("/narrow/two"),
        Some(
            [
                Region {
                    address: 0x1000,
                    size: 0x10
                },
                Region {
                    address: 0x2000,
                    size: 0x20
                }
            ]
            .into()
        )
    );
    assert_eq!(reg("/narrow/partial"), None);
    assert_eq!(reg("/narrow/empty"), Some(Vec::new()));
    assert_eq!(reg("/narrow/none"), None);
    assert_eq!(reg("/pci/device"), None);
    assert_eq!(
        reg("/addressless/cpu"),
        Some(
            [Region {
                address: 3,
                size: 0
            }]
            .into()
        )
    );
    assert_eq!(reg("/cellless/device"), None);
    assert_eq!(
        parsed.find("/narrow/two").and_then(Node::region),
        Some(Region {
            address: 0x1000,
            size: 0x10
        })
    );
    assert_eq!(parsed.find("/narrow/empty").and_then(Node::region), None);
    let narrow = parsed.find("/narrow").expect("narrow");
    assert_eq!((narrow.address_cells(), narrow.size_cells()), (1, 1));
    assert_eq!(
        (parsed.root().address_cells(), parsed.root().size_cells()),
        (2, 1)
    );
}

#[test]
fn decodes_interrupts_for_the_gic() {
    let bytes = tree(|root| {
        root.cells("interrupt-parent", &[1]);
        root.node("gic", |gic| {
            gic.cells("phandle", &[1])
                .cells("#interrupt-cells", &[3])
                .flag("interrupt-controller");
        });
        root.node("device", |device| {
            device.cells(
                "interrupts",
                &[
                    0, 5, 4, 1, 2, 1, 2, 3, 8, 3, 4, 2, 4, 0, 0, 0, 988, 4, 1, 16, 0x104,
                ],
            );
        });
        root.node("bus", |bus| {
            bus.node("nested", |nested| {
                nested.cells("interrupts", &[0, 7, 0x104]);
            });
        });
        root.node("partial", |device| {
            device.cells("interrupts", &[0, 1]);
        });
        root.node("silent", |_| {});
        root.node("two-cell", |controller| {
            controller
                .cells("phandle", &[2])
                .cells("#interrupt-cells", &[2]);
        });
        root.node("of-two-cells", |device| {
            device
                .cells("interrupt-parent", &[2])
                .cells("interrupts", &[0, 1, 4]);
        });
        root.node("orphan", |device| {
            device
                .cells("interrupt-parent", &[99])
                .cells("interrupts", &[0, 1, 4]);
        });
        root.node("a", |node| {
            node.cells("phandle", &[3]).cells("interrupt-parent", &[4]);
        });
        root.node("b", |node| {
            node.cells("phandle", &[4]).cells("interrupt-parent", &[3]);
        });
        root.node("circular", |device| {
            device
                .cells("interrupt-parent", &[3])
                .cells("interrupts", &[0, 1, 4]);
        });
    });
    let parsed = parse(&bytes);
    let node = |path| parsed.find(path).expect("node");
    let device = node("/device");
    assert_eq!(device.interrupt_parent().map(Node::name), Some("gic"));
    let interrupts: Vec<_> = device.interrupts().collect();
    assert_eq!(
        interrupts,
        [
            Interrupt {
                kind: InterruptKind::Spi,
                number: 5,
                trigger: Trigger::Level,
                flags: 4
            },
            Interrupt {
                kind: InterruptKind::Ppi,
                number: 2,
                trigger: Trigger::Edge,
                flags: 1
            },
            Interrupt {
                kind: InterruptKind::ExtendedSpi,
                number: 3,
                trigger: Trigger::Level,
                flags: 8
            },
            Interrupt {
                kind: InterruptKind::ExtendedPpi,
                number: 4,
                trigger: Trigger::Edge,
                flags: 2
            },
        ]
    );
    assert_eq!(
        interrupts
            .iter()
            .map(|interrupt| interrupt.id())
            .collect::<Vec<_>>(),
        [37, 18, 4099, 1060]
    );
    // By position: an unknown kind, numbers beyond their kind's range, and beyond the last.
    assert_eq!(device.interrupt(1).map(Interrupt::id), Some(18));
    assert_eq!(device.interrupt(4), None);
    assert_eq!(device.interrupt(5), None);
    assert_eq!(device.interrupt(6), None);
    assert_eq!(device.interrupt(7), None);
    // Inherited from the root through a parent without `interrupt-parent`, with GICv2's CPU mask.
    assert_eq!(
        node("/bus/nested").interrupt(0),
        Some(Interrupt {
            kind: InterruptKind::Spi,
            number: 7,
            trigger: Trigger::Level,
            flags: 0x104
        })
    );
    assert_eq!(node("/partial").interrupts().count(), 0);
    assert_eq!(node("/silent").interrupt(0), None);
    assert_eq!(
        node("/of-two-cells").interrupt_parent().map(Node::name),
        Some("two-cell")
    );
    assert_eq!(node("/of-two-cells").interrupt(0), None);
    assert!(node("/orphan").interrupt_parent().is_none());
    assert!(node("/circular").interrupt_parent().is_none());
    // A tree without an interrupt controller.
    let bytes = tree(|root| {
        root.node("device", |device| {
            device.cells("interrupts", &[0, 1, 4]);
        });
    });
    assert_eq!(
        parse(&bytes)
            .find("/device")
            .and_then(|device| device.interrupt(0)),
        None
    );
}

#[test]
fn reads_chosen_without_its_properties() {
    let bytes = tree(|root| {
        root.node("chosen", |chosen| {
            chosen.cells("stdout-path", &[1]);
        });
    });
    let parsed = parse(&bytes);
    assert!(parsed.chosen().is_some());
    assert!(parsed.bootargs().is_none());
    assert!(parsed.stdout().is_none());
}
