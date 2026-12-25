// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The kernel's queries: against trees approximating those QEMU's `virt` machine, with GICv3, and Firecracker give an arm64 guest, and against trees of each case they leave out.

use crate::builder::{Builder, tree};
use crate::parse::END;
use crate::{
    Conduit, Cpu, DeviceTree, EnableMethod, Gic, GicV2, GicV3, Interrupt, InterruptKind, Its,
    MsiMap, PciHost, Psci, PsciVersion, Region, Reserved, Space, Timer, Trigger, Uart, UartKind,
    V2mFrame, Window,
};
use std::vec;
use std::vec::Vec;

/// The phandles of QEMU's tree: the fixed clock, the first CPU, the GIC and its ITS.
const QEMU_CLOCK: u32 = 0x8000;
const QEMU_GIC: u32 = 0x8002;
const QEMU_ITS: u32 = 0x8003;

/// A tree as QEMU 10's `virt` machine gives it, with `gic-version=3` and two CPUs, as `dtc` decompiles it, less its flash, GPIO keys and some of its MMIO transports.
fn qemu() -> Vec<u8> {
    tree(|root| {
        root.cells("interrupt-parent", &[QEMU_GIC])
            .string("model", "linux,dummy-virt")
            .cells("#size-cells", &[2])
            .cells("#address-cells", &[2])
            .string("compatible", "linux,dummy-virt");
        root.node("psci", |psci| {
            psci.cells("migrate", &[0xc400_0005])
                .cells("cpu_on", &[0xc400_0003])
                .cells("cpu_off", &[0x8400_0002])
                .cells("cpu_suspend", &[0xc400_0001])
                .string("method", "hvc")
                .strings("compatible", &["arm,psci-1.0", "arm,psci-0.2", "arm,psci"]);
        });
        root.node("memory@40000000", |memory| {
            memory
                .cells("reg", &[0, 0x4000_0000, 0, 0x2000_0000])
                .string("device_type", "memory");
        });
        root.node("platform-bus@c000000", |bus| {
            bus.cells("interrupt-parent", &[QEMU_GIC])
                .cells("ranges", &[0, 0, 0x0c00_0000, 0x0200_0000])
                .cells("#address-cells", &[1])
                .cells("#size-cells", &[1])
                .strings("compatible", &["qemu,platform", "simple-bus"]);
        });
        root.node("fw-cfg@9020000", |node| {
            node.flag("dma-coherent")
                .cells("reg", &[0, 0x0902_0000, 0, 0x18])
                .string("compatible", "qemu,fw-cfg-mmio");
        });
        root.node("virtio_mmio@a000000", |node| {
            node.flag("dma-coherent")
                .cells("interrupts", &[0, 0x10, 1])
                .cells("reg", &[0, 0x0a00_0000, 0, 0x200])
                .string("compatible", "virtio,mmio");
        });
        root.node("pcie@10000000", |pcie| {
            pcie.cells("interrupt-map-mask", &[0x1800, 0, 0, 7])
                .cells("interrupt-map", &[0, 0, 0, 1, QEMU_GIC, 0, 0, 0, 3, 4])
                .cells("#interrupt-cells", &[1])
                .cells(
                    "ranges",
                    &[
                        0x0100_0000,
                        0,
                        0,
                        0,
                        0x3eff_0000,
                        0,
                        0x1_0000, // I/O
                        0x0200_0000,
                        0,
                        0x1000_0000,
                        0,
                        0x1000_0000,
                        0,
                        0x2eff_0000, // 32-bit memory
                        0x0300_0000,
                        0x80,
                        0,
                        0x80,
                        0,
                        0x80,
                        0, // 64-bit memory
                    ],
                )
                .cells("reg", &[0x40, 0x1000_0000, 0, 0x1000_0000])
                .cells("msi-map", &[0, QEMU_ITS, 0, 0x1_0000])
                .flag("dma-coherent")
                .cells("bus-range", &[0, 0xff])
                .cells("linux,pci-domain", &[0])
                .cells("#size-cells", &[2])
                .cells("#address-cells", &[3])
                .string("device_type", "pci")
                .string("compatible", "pci-host-ecam-generic");
        });
        root.node("pl031@9010000", |rtc| {
            rtc.string("clock-names", "apb_pclk")
                .cells("clocks", &[QEMU_CLOCK])
                .cells("interrupts", &[0, 2, 4])
                .cells("reg", &[0, 0x0901_0000, 0, 0x1000])
                .strings("compatible", &["arm,pl031", "arm,primecell"]);
        });
        root.node("pl011@9000000", |uart| {
            uart.strings("clock-names", &["uartclk", "apb_pclk"])
                .cells("clocks", &[QEMU_CLOCK, QEMU_CLOCK])
                .cells("interrupts", &[0, 1, 4])
                .cells("reg", &[0, 0x0900_0000, 0, 0x1000])
                .strings("compatible", &["arm,pl011", "arm,primecell"]);
        });
        root.node("pmu", |pmu| {
            pmu.cells("interrupts", &[1, 7, 4])
                .string("compatible", "arm,armv8-pmuv3");
        });
        root.node("intc@8000000", |gic| {
            gic.cells("phandle", &[QEMU_GIC])
                .cells("interrupts", &[1, 9, 4])
                .cells(
                    "reg",
                    &[0, 0x0800_0000, 0, 0x1_0000, 0, 0x080a_0000, 0, 0x00f6_0000],
                )
                .cells("#redistributor-regions", &[1])
                .string("compatible", "arm,gic-v3")
                .flag("ranges")
                .cells("#size-cells", &[2])
                .cells("#address-cells", &[2])
                .flag("interrupt-controller")
                .cells("#interrupt-cells", &[3]);
            gic.node("its@8080000", |its| {
                its.cells("phandle", &[QEMU_ITS])
                    .cells("reg", &[0, 0x0808_0000, 0, 0x2_0000])
                    .cells("#msi-cells", &[1])
                    .flag("msi-controller")
                    .string("compatible", "arm,gic-v3-its");
            });
        });
        root.node("cpus", |cpus| {
            cpus.cells("#size-cells", &[0])
                .cells("#address-cells", &[1]);
            cpus.node("cpu-map", |map| {
                map.node("socket0", |socket| {
                    socket.node("cluster0", |cluster| {
                        cluster.node("core0", |core| {
                            core.cells("cpu", &[0x8001]);
                        });
                    });
                });
            });
            for (index, name) in ["cpu@0", "cpu@1"].into_iter().enumerate() {
                cpus.node(name, |cpu| {
                    cpu.cells("phandle", &[0x8001 + index as u32 * 0x10])
                        .cells("reg", &[index as u32])
                        .string("enable-method", "psci")
                        .string("compatible", "arm,cortex-a57")
                        .string("device_type", "cpu");
                });
            }
        });
        root.node("timer", |timer| {
            timer
                .cells("interrupts", &[1, 13, 4, 1, 14, 4, 1, 11, 4, 1, 10, 4])
                .flag("always-on")
                .strings("compatible", &["arm,armv8-timer", "arm,armv7-timer"]);
        });
        root.node("apb-pclk", |clock| {
            clock
                .cells("phandle", &[QEMU_CLOCK])
                .string("clock-output-names", "clk24mhz")
                .cells("clock-frequency", &[24_000_000])
                .cells("#clock-cells", &[0])
                .string("compatible", "fixed-clock");
        });
        root.node("aliases", |aliases| {
            aliases.string("serial0", "/pl011@9000000");
        });
        root.node("chosen", |chosen| {
            chosen
                .property("rng-seed", &[0x5a; 32])
                .string("stdout-path", "/pl011@9000000")
                .string("bootargs", "ip=dhcp -- serve");
        });
    })
}

/// A tree as Firecracker gives an arm64 guest of two vCPUs and 1 GiB, its devices on PCI, after its `fdt.rs`: a 16550 rather than a PL011, which no `stdout-path` names, and CPUs of two cells an address.
fn firecracker() -> Vec<u8> {
    tree(|root| {
        root.string("compatible", "linux,dummy-virt")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .cells("interrupt-parent", &[1]);
        root.node("cpus", |cpus| {
            cpus.cells("#address-cells", &[2])
                .cells("#size-cells", &[0]);
            for (index, name) in ["cpu@0", "cpu@1"].into_iter().enumerate() {
                cpus.node(name, |cpu| {
                    cpu.string("device_type", "cpu")
                        .string("compatible", "arm,arm-v8")
                        .string("enable-method", "psci")
                        .cells("reg", &[0, index as u32]);
                });
            }
        });
        root.node("memory@80000000", |memory| {
            memory
                .string("device_type", "memory")
                .cells("reg", &[0, 0x8000_0000, 0, 0x4000_0000]);
        });
        root.node("chosen", |chosen| {
            chosen.string("bootargs", "keep_bootcon console=ttyS0 reboot=k panic=1");
        });
        root.node("intc", |gic| {
            gic.string("compatible", "arm,gic-v3")
                .flag("interrupt-controller")
                .cells("#interrupt-cells", &[3])
                .cells(
                    "reg",
                    &[0, 0x3fff_0000, 0, 0x1_0000, 0, 0x3ffb_0000, 0, 0x4_0000],
                )
                .cells("phandle", &[1])
                .cells("#address-cells", &[2])
                .cells("#size-cells", &[2])
                .flag("ranges")
                .cells("interrupts", &[1, 9, 4]);
            gic.node("msic", |its| {
                its.string("compatible", "arm,gic-v3-its")
                    .flag("msi-controller")
                    .cells("phandle", &[2])
                    .cells("reg", &[0, 0x3fe9_0000, 0, 0x2_0000]);
            });
        });
        root.node("apb-pclk", |clock| {
            clock
                .string("compatible", "fixed-clock")
                .cells("#clock-cells", &[0])
                .cells("clock-frequency", &[24_000_000])
                .string("clock-output-names", "clk24mhz")
                .cells("phandle", &[3]);
        });
        root.node("timer", |timer| {
            timer
                .string("compatible", "arm,armv8-timer")
                .flag("always-on")
                .cells("interrupts", &[1, 13, 4, 1, 14, 4, 1, 11, 4, 1, 10, 4]);
        });
        root.node("psci", |psci| {
            psci.string("compatible", "arm,psci-0.2")
                .string("method", "hvc");
        });
        root.node("uart@40002000", |uart| {
            uart.string("compatible", "ns16550a")
                .cells("reg", &[0, 0x4000_2000, 0, 0x1000])
                .cells("clocks", &[3])
                .string("clock-names", "apb_pclk")
                .cells("interrupts", &[0, 1, 1]);
        });
        root.node("rtc@40001000", |rtc| {
            rtc.strings("compatible", &["arm,pl031", "arm,primecell"])
                .cells("reg", &[0, 0x4000_1000, 0, 0x1000])
                .cells("clocks", &[3])
                .string("clock-names", "apb_pclk");
        });
        root.node("pci@40100000", |pci| {
            pci.string("compatible", "pci-host-ecam-generic")
                .string("device_type", "pci")
                .cells(
                    "ranges",
                    &[
                        0x0200_0000,
                        0,
                        0x5000_0000,
                        0,
                        0x5000_0000,
                        0,
                        0x2000_0000, // 32-bit memory
                        0x4300_0000,
                        0x1,
                        0,
                        0x1,
                        0,
                        0x1,
                        0, // 64-bit prefetchable memory
                    ],
                )
                .cells("reg", &[0, 0x4010_0000, 0, 0x1000_0000])
                .cells("#address-cells", &[3])
                .cells("#size-cells", &[2])
                .flag("dma-coherent")
                .cells("msi-parent", &[2]);
        });
    })
}

/// The tree of `bytes`, which must parse.
fn parse(bytes: &[u8]) -> DeviceTree<'_> {
    DeviceTree::parse(bytes).expect("parsed")
}

/// A level-triggered interrupt of `kind` and `number`, with flags 4, high, as QEMU and Firecracker give them for GICv3.
fn level(kind: InterruptKind, number: u32) -> Interrupt {
    Interrupt {
        kind,
        number,
        trigger: Trigger::Level,
        flags: 4,
    }
}

#[test]
fn reads_qemus_virt_machine() {
    let bytes = qemu();
    let parsed = parse(&bytes);
    assert_eq!(
        parsed.memory(),
        [Region {
            address: 0x4000_0000,
            size: 0x2000_0000
        }]
    );
    assert_eq!(parsed.reserved(), []);
    assert_eq!(parsed.bootargs(), Some(&b"ip=dhcp -- serve"[..]));
    assert_eq!(
        parsed.cpus(),
        [
            Cpu {
                id: 0,
                enable_method: Some(EnableMethod::Psci)
            },
            Cpu {
                id: 1,
                enable_method: Some(EnableMethod::Psci)
            }
        ]
    );
    assert_eq!(
        parsed.psci(),
        Some(Psci {
            conduit: Conduit::Hvc,
            version: PsciVersion::V1_0
        })
    );
    assert_eq!(
        parsed.interrupt_controller(),
        Some(Gic::V3(GicV3 {
            distributor: Region {
                address: 0x0800_0000,
                size: 0x1_0000
            },
            redistributors: vec![Region {
                address: 0x080a_0000,
                size: 0x00f6_0000
            }],
            its: vec![Its {
                region: Region {
                    address: 0x0808_0000,
                    size: 0x2_0000
                },
                phandle: Some(QEMU_ITS),
                msi_controller: true,
            }],
            phandle: Some(QEMU_GIC),
        }))
    );
    let timer = parsed.timer().expect("timer");
    assert_eq!(
        timer,
        Timer {
            secure_physical: Some(level(InterruptKind::Ppi, 13)),
            physical: Some(level(InterruptKind::Ppi, 14)),
            virtual_timer: Some(level(InterruptKind::Ppi, 11)),
            hypervisor: Some(level(InterruptKind::Ppi, 10)),
            frequency: None,
        }
    );
    assert_eq!(timer.virtual_timer.map(Interrupt::id), Some(27));
    assert_eq!(
        parsed.performance_monitor(),
        Some(level(InterruptKind::Ppi, 7))
    );
    assert_eq!(parsed.performance_monitor().map(Interrupt::id), Some(23));
    assert_eq!(
        parsed.pci_hosts(),
        [PciHost {
            ecam: Region {
                address: 0x40_1000_0000,
                size: 0x1000_0000
            },
            first_bus: 0,
            last_bus: 255,
            domain: 0,
            windows: vec![
                Window {
                    space: Space::Io,
                    prefetchable: false,
                    pci_address: 0,
                    cpu_address: 0x3eff_0000,
                    size: 0x1_0000
                },
                Window {
                    space: Space::Memory32,
                    prefetchable: false,
                    pci_address: 0x1000_0000,
                    cpu_address: 0x1000_0000,
                    size: 0x2eff_0000,
                },
                Window {
                    space: Space::Memory64,
                    prefetchable: false,
                    pci_address: 0x80_0000_0000,
                    cpu_address: 0x80_0000_0000,
                    size: 0x80_0000_0000,
                },
            ],
            dma_coherent: true,
            msi_parent: None,
            msi_map: vec![MsiMap {
                requester_id_base: 0,
                controller: QEMU_ITS,
                msi_base: 0,
                length: 0x1_0000
            }],
            msi_map_mask: u32::MAX,
        }]
    );
    let console = parsed.console().expect("console");
    assert_eq!(
        console,
        Uart {
            kind: UartKind::Pl011,
            region: Region {
                address: 0x0900_0000,
                size: 0x1000
            },
            interrupt: Some(level(InterruptKind::Spi, 1)),
            clock_frequency: None,
        }
    );
    assert_eq!(console.interrupt.map(Interrupt::id), Some(33));
    assert_eq!(
        parsed.rtc(),
        Some(Region {
            address: 0x0901_0000,
            size: 0x1000
        })
    );
    assert_eq!(
        parsed.stdout().map(|node| node.name()),
        Some("pl011@9000000")
    );
    assert_eq!(
        parsed.find("serial0").map(|node| node.name()),
        Some("pl011@9000000")
    );
    // The fixed clock's frequency, by the phandle the UART's `clocks` names.
    let clock = parsed.find_phandle(QEMU_CLOCK).expect("clock");
    assert_eq!(
        clock
            .property("clock-frequency")
            .and_then(|frequency| frequency.as_u32()),
        Some(24_000_000)
    );
}

#[test]
fn reads_firecrackers_machine() {
    let bytes = firecracker();
    let parsed = parse(&bytes);
    // Firecracker's tree, as this one is, may have no performance monitors.
    assert_eq!(parsed.performance_monitor(), None);
    assert_eq!(
        parsed.memory(),
        [Region {
            address: 0x8000_0000,
            size: 0x4000_0000
        }]
    );
    assert_eq!(
        parsed.bootargs(),
        Some(&b"keep_bootcon console=ttyS0 reboot=k panic=1"[..])
    );
    assert_eq!(
        parsed.cpus().iter().map(|cpu| cpu.id).collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(
        parsed.psci(),
        Some(Psci {
            conduit: Conduit::Hvc,
            version: PsciVersion::V0_2
        })
    );
    assert_eq!(
        parsed.interrupt_controller(),
        Some(Gic::V3(GicV3 {
            distributor: Region {
                address: 0x3fff_0000,
                size: 0x1_0000
            },
            redistributors: vec![Region {
                address: 0x3ffb_0000,
                size: 0x4_0000
            }],
            its: vec![Its {
                region: Region {
                    address: 0x3fe9_0000,
                    size: 0x2_0000
                },
                phandle: Some(2),
                msi_controller: true
            }],
            phandle: Some(1),
        }))
    );
    assert_eq!(
        parsed
            .timer()
            .and_then(|timer| timer.virtual_timer)
            .map(Interrupt::id),
        Some(27)
    );
    // No `stdout-path`: the first UART.
    assert!(parsed.stdout().is_none());
    assert_eq!(
        parsed.console(),
        Some(Uart {
            kind: UartKind::Ns16550 {
                register_shift: 0,
                register_width: 1
            },
            region: Region {
                address: 0x4000_2000,
                size: 0x1000
            },
            interrupt: Some(Interrupt {
                kind: InterruptKind::Spi,
                number: 1,
                trigger: Trigger::Edge,
                flags: 1
            }),
            clock_frequency: None,
        })
    );
    assert_eq!(
        parsed.rtc(),
        Some(Region {
            address: 0x4000_1000,
            size: 0x1000
        })
    );
    // Without `bus-range`, `linux,pci-domain` or `msi-map`.
    let hosts = parsed.pci_hosts();
    assert_eq!(hosts.len(), 1);
    let host = &hosts[0];
    assert_eq!((host.first_bus, host.last_bus, host.domain), (0, 255, 0));
    assert_eq!(
        host.ecam,
        Region {
            address: 0x4010_0000,
            size: 0x1000_0000
        }
    );
    assert_eq!(host.msi_parent, Some(2));
    assert_eq!(host.msi_map, []);
    assert_eq!(
        host.windows[1],
        Window {
            space: Space::Memory64,
            prefetchable: true,
            pci_address: 0x1_0000_0000,
            cpu_address: 0x1_0000_0000,
            size: 0x1_0000_0000
        }
    );
}

#[test]
fn reads_memory_and_its_reservations() {
    let mut builder = Builder::default();
    builder.reserve(0x4000_0000, 0x1000);
    builder
        .node("", |root| {
            root.cells("#address-cells", &[1])
                .cells("#size-cells", &[1]);
            root.node("memory@40000000", |memory| {
                memory
                    .string("device_type", "memory")
                    .cells("reg", &[0x4000_0000, 0x1000_0000, 0x6000_0000, 0x1000_0000]);
            });
            root.node("memory@80000000", |memory| {
                memory
                    .string("device_type", "memory")
                    .string("status", "disabled")
                    .cells("reg", &[0x8000_0000, 0x1000]);
            });
            root.node("memory@90000000", |memory| {
                memory
                    .string("device_type", "memory")
                    .cells("reg", &[0x9000_0000]);
            });
            root.node("reserved-memory", |reserved| {
                reserved
                    .cells("#address-cells", &[2])
                    .cells("#size-cells", &[2])
                    .flag("ranges");
                reserved.node("firmware@48000000", |region| {
                    region
                        .cells("reg", &[0, 0x4800_0000, 0, 0x10_0000])
                        .flag("no-map");
                });
                reserved.node("pool", |region| {
                    region.cells(
                        "reg",
                        &[0, 0x4900_0000, 0, 0x1000, 0, 0x4a00_0000, 0, 0x2000],
                    );
                });
                reserved.node("dynamic", |region| {
                    region.cells("size", &[0, 0x1000]);
                });
                reserved.node("disabled@4b000000", |region| {
                    region
                        .string("status", "disabled")
                        .cells("reg", &[0, 0x4b00_0000, 0, 0x1000]);
                });
            });
            root.node("chosen", |chosen| {
                chosen.property("bootargs", b"unterminated");
            });
        })
        .word(END);
    let bytes = builder.build();
    let parsed = parse(&bytes);
    assert_eq!(
        parsed.memory(),
        [
            Region {
                address: 0x4000_0000,
                size: 0x1000_0000
            },
            Region {
                address: 0x6000_0000,
                size: 0x1000_0000
            }
        ]
    );
    let reserved = |address, size, no_map| Reserved {
        region: Region { address, size },
        no_map,
    };
    assert_eq!(
        parsed.reserved(),
        [
            reserved(0x4000_0000, 0x1000, false),
            reserved(0x4800_0000, 0x10_0000, true),
            reserved(0x4900_0000, 0x1000, false),
            reserved(0x4a00_0000, 0x2000, false),
        ]
    );
    assert_eq!(parsed.bootargs(), Some(&b"unterminated"[..]));
}

#[test]
fn reads_each_enable_method() {
    let bytes = tree(|root| {
        root.node("cpus", |cpus| {
            cpus.cells("#address-cells", &[2])
                .cells("#size-cells", &[0]);
            let methods: [(&str, &[u32], &str); 6] = [
                ("cpu@0", &[0, 0], "psci"),
                ("cpu@1", &[0, 1], "spin-table"),
                ("cpu@100", &[1, 0x100], "spin-table"),
                ("cpu@2", &[0, 2], "vendor,method"),
                ("cpu@3", &[0, 3], ""),
                ("cpu@4", &[0], "psci"),
            ];
            for (name, reg, method) in methods {
                cpus.node(name, |cpu| {
                    cpu.string("device_type", "cpu").cells("reg", reg);
                    if !method.is_empty() {
                        cpu.string("enable-method", method);
                    }
                    if name == "cpu@1" {
                        cpu.cells("cpu-release-addr", &[0, 0x8000_fff8]);
                    }
                });
            }
            cpus.node("cpu@5", |cpu| {
                cpu.string("device_type", "cpu")
                    .cells("reg", &[0, 5])
                    .string("status", "disabled");
            });
            cpus.node("cpu@6", |cpu| {
                cpu.string("device_type", "cpu")
                    .cells("reg", &[0, 6])
                    .string("status", "fail");
            });
            cpus.node("l2-cache", |cache| {
                cache.string("compatible", "cache");
            });
        });
    });
    let parsed = parse(&bytes);
    assert_eq!(
        parsed.cpus(),
        [
            Cpu {
                id: 0,
                enable_method: Some(EnableMethod::Psci)
            },
            Cpu {
                id: 1,
                enable_method: Some(EnableMethod::SpinTable {
                    release_address: 0x8000_fff8
                })
            },
            Cpu {
                id: 0x1_0000_0100,
                enable_method: Some(EnableMethod::Other("spin-table"))
            },
            Cpu {
                id: 2,
                enable_method: Some(EnableMethod::Other("vendor,method"))
            },
            Cpu {
                id: 3,
                enable_method: None
            },
            Cpu {
                id: 5,
                enable_method: None
            },
        ]
    );
    // Without `/cpus`.
    let bytes = tree(|_| {});
    assert_eq!(parse(&bytes).cpus(), []);
}

#[test]
fn reads_each_psci() {
    let psci = |compatible: &str, method: Option<&str>, status: &str| {
        let bytes = tree(|root| {
            root.node("psci", |psci| {
                psci.string("compatible", compatible)
                    .string("status", status);
                if let Some(method) = method {
                    psci.string("method", method);
                }
            });
        });
        parse(&bytes).psci()
    };
    assert_eq!(
        psci("arm,psci", Some("smc"), "okay"),
        Some(Psci {
            conduit: Conduit::Smc,
            version: PsciVersion::V0_1
        })
    );
    assert_eq!(
        psci("arm,psci-1.0", Some("hvc"), "ok"),
        Some(Psci {
            conduit: Conduit::Hvc,
            version: PsciVersion::V1_0
        })
    );
    assert_eq!(psci("arm,psci-0.2", Some("svc"), "okay"), None);
    assert_eq!(psci("arm,psci-0.2", None, "okay"), None);
    // A `method` that is not a string.
    let bytes = tree(|root| {
        root.node("psci", |psci| {
            psci.string("compatible", "arm,psci-0.2")
                .cells("method", &[1]);
        });
    });
    assert_eq!(parse(&bytes).psci(), None);
    assert_eq!(psci("arm,psci-0.2", Some("hvc"), "disabled"), None);
}

#[test]
fn reads_gicv2_and_its_frames() {
    let bytes = tree(|root| {
        root.cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .cells("interrupt-parent", &[1]);
        root.node("interrupt-controller@8000000", |gic| {
            gic.strings("compatible", &["arm,cortex-a15-gic", "arm,gic-400"])
                .cells(
                    "reg",
                    &[0, 0x0800_0000, 0, 0x1_0000, 0, 0x0801_0000, 0, 0x1_0000],
                )
                .cells("phandle", &[1])
                .cells("#interrupt-cells", &[3])
                .cells("#address-cells", &[2])
                .cells("#size-cells", &[2]);
            gic.node("v2m@8020000", |frame| {
                frame
                    .string("compatible", "arm,gic-v2m-frame")
                    .flag("msi-controller")
                    .cells("phandle", &[2])
                    .cells("reg", &[0, 0x0802_0000, 0, 0x1000])
                    .cells("arm,msi-base-spi", &[64])
                    .cells("arm,msi-num-spis", &[32]);
            });
            gic.node("v2m@8030000", |frame| {
                frame
                    .string("compatible", "arm,gic-v2m-frame")
                    .cells("reg", &[0, 0x0803_0000, 0, 0x1000]);
            });
            gic.node("v2m@8040000", |frame| {
                frame
                    .string("compatible", "arm,gic-v2m-frame")
                    .string("status", "disabled")
                    .cells("reg", &[0, 0x0804_0000, 0, 0x1000]);
            });
            gic.node("v2m", |frame| {
                frame.string("compatible", "arm,gic-v2m-frame");
            });
        });
        root.node("timer", |timer| {
            timer
                .string("compatible", "arm,armv7-timer")
                .cells("clock-frequency", &[62_500_000])
                .cells("interrupts", &[1, 13, 0xf08, 1, 14, 0xf08]);
        });
    });
    let parsed = parse(&bytes);
    assert_eq!(
        parsed.interrupt_controller(),
        Some(Gic::V2(GicV2 {
            distributor: Region {
                address: 0x0800_0000,
                size: 0x1_0000
            },
            cpu_interface: Region {
                address: 0x0801_0000,
                size: 0x1_0000
            },
            frames: vec![
                V2mFrame {
                    region: Region {
                        address: 0x0802_0000,
                        size: 0x1000
                    },
                    phandle: Some(2),
                    msi_controller: true,
                    base_spi: Some(64),
                    spi_count: Some(32),
                },
                V2mFrame {
                    region: Region {
                        address: 0x0803_0000,
                        size: 0x1000
                    },
                    phandle: None,
                    msi_controller: false,
                    base_spi: None,
                    spi_count: None,
                },
            ],
            phandle: Some(1),
        }))
    );
    // An armv7 timer of two interrupts, with its frequency.
    let timer = parsed.timer().expect("timer");
    assert_eq!(
        timer
            .physical
            .map(|interrupt| (interrupt.id(), interrupt.trigger)),
        Some((30, Trigger::Level))
    );
    assert_eq!(
        (timer.virtual_timer, timer.hypervisor, timer.frequency),
        (None, None, Some(62_500_000))
    );
}

#[test]
fn reads_gicv3s_redistributor_regions() {
    let gic = |compatible: &str, reg: &[u32], regions: Option<u32>| {
        let bytes = tree(|root| {
            root.cells("#address-cells", &[1])
                .cells("#size-cells", &[1]);
            root.node("gic", |gic| {
                gic.string("compatible", compatible);
                if !reg.is_empty() {
                    gic.cells("reg", reg);
                }
                if let Some(regions) = regions {
                    gic.cells("#redistributor-regions", &[regions]);
                }
                gic.node("its", |its| {
                    its.string("compatible", "arm,gic-v3-its");
                });
            });
        });
        parse(&bytes).interrupt_controller()
    };
    let region = |address| Region {
        address,
        size: 0x1_0000,
    };
    assert_eq!(
        gic(
            "arm,gic-v3",
            &[0, 0x1_0000, 0x1, 0x1_0000, 0x2, 0x1_0000, 0x3, 0x1_0000],
            Some(2)
        ),
        Some(Gic::V3(GicV3 {
            distributor: region(0),
            redistributors: vec![region(0x1), region(0x2)],
            its: vec![],
            phandle: None
        }))
    );
    // More regions than `reg` has.
    assert_eq!(
        gic("arm,gic-v3", &[0, 0x1_0000], Some(2)),
        Some(Gic::V3(GicV3 {
            distributor: region(0),
            redistributors: vec![],
            its: vec![],
            phandle: None
        }))
    );
    assert_eq!(gic("arm,gic-v3", &[], None), None);
    assert_eq!(gic("arm,gic-v3", &[0, 1, 2], None), None);
    assert_eq!(gic("arm,gic-400", &[0, 0x1_0000], None), None);
    assert_eq!(gic("arm,gic-v1", &[0, 0x1_0000], None), None);
    // A `reg` of no entries.
    let bytes = tree(|root| {
        root.node("gic", |gic| {
            gic.string("compatible", "arm,gic-v3").flag("reg");
        });
    });
    assert_eq!(parse(&bytes).interrupt_controller(), None);
}

#[test]
fn reads_pci_hosts_defaults_and_malformed_properties() {
    let bytes = tree(|root| {
        root.cells("#address-cells", &[2])
            .cells("#size-cells", &[2]);
        root.node("pcie@0", |pci| {
            pci.string("compatible", "pci-host-ecam-generic")
                .cells("reg", &[0, 0x3000_0000, 0, 0x1000_0000])
                .cells("bus-range", &[0x10])
                .cells("msi-map", &[0, 1, 0])
                .cells("msi-map-mask", &[0xff])
                .cells("linux,pci-domain", &[3])
                .cells("#address-cells", &[3])
                .cells("#size-cells", &[1])
                .cells(
                    "ranges",
                    &[
                        0x4000_0000,
                        0,
                        0,
                        0,
                        0x3000_0000,
                        0x1000_0000,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0x10,
                    ],
                );
        });
        root.node("pcie@1", |pci| {
            pci.string("compatible", "pci-host-ecam-generic")
                .cells("reg", &[0, 0x4000_0000, 0, 0x1000_0000])
                .cells("bus-range", &[0x100, 0x200])
                .cells("#address-cells", &[2])
                .cells("ranges", &[0x0200_0000, 0, 0, 0, 0, 0, 0x1000]);
        });
        root.node("pcie@2", |pci| {
            pci.string("compatible", "pci-host-ecam-generic")
                .string("status", "disabled")
                .cells("reg", &[0, 0, 0, 0x1000]);
        });
        root.node("pcie@3", |pci| {
            pci.string("compatible", "pci-host-ecam-generic");
        });
        root.node("pcie@4", |pci| {
            pci.string("compatible", "pci-host-ecam-generic")
                .cells("reg", &[0, 0x5000_0000, 0, 0x1000_0000])
                .cells("bus-range", &[5, 2]);
        });
    });
    let parsed = parse(&bytes);
    let hosts = parsed.pci_hosts();
    assert_eq!(hosts.len(), 3);
    let (first, second) = (&hosts[0], &hosts[1]);
    // A malformed `bus-range` or `msi-map` is as none.
    assert_eq!(
        (
            first.first_bus,
            first.last_bus,
            first.domain,
            first.msi_map_mask
        ),
        (0, 255, 3, 0xff)
    );
    assert_eq!(first.msi_map, []);
    assert!(!first.dma_coherent);
    assert_eq!(
        first.windows,
        [
            Window {
                space: Space::Configuration,
                prefetchable: true,
                pci_address: 0,
                cpu_address: 0x3000_0000,
                size: 0x1000_0000
            },
            Window {
                space: Space::Configuration,
                prefetchable: false,
                pci_address: 0,
                cpu_address: 0,
                size: 0x10
            },
        ]
    );
    // Buses beyond 255 are bounded to it; `ranges` of a bridge without PCI's 3 cells an address are left out.
    assert_eq!((second.first_bus, second.last_bus), (255, 255));
    assert_eq!(second.windows, []);
    // A `bus-range` that ends before it starts is as none.
    assert_eq!((hosts[2].first_bus, hosts[2].last_bus), (0, 255));
}

#[test]
fn finds_the_console() {
    let console = |contents: &dyn Fn(&mut Builder)| {
        let bytes = tree(|root| {
            root.cells("interrupt-parent", &[1])
                .cells("#address-cells", &[2])
                .cells("#size-cells", &[2]);
            root.node("gic", |gic| {
                gic.cells("phandle", &[1]).cells("#interrupt-cells", &[3]);
            });
            contents(root);
        });
        parse(&bytes).console()
    };
    // `stdout-path` with options, through an alias, to a DesignWare UART of 32-bit registers.
    assert_eq!(
        console(&|root| {
            root.node("aliases", |aliases| {
                aliases.string("serial0", "/serial@1000");
            });
            root.node("chosen", |chosen| {
                chosen.string("stdout-path", "serial0:115200n8");
            });
            root.node("serial@0", |uart| {
                uart.string("compatible", "arm,pl011")
                    .cells("reg", &[0, 0, 0, 0x1000]);
            });
            root.node("serial@1000", |uart| {
                uart.strings("compatible", &["snps,dw-apb-uart"])
                    .cells("reg", &[0, 0x1000, 0, 0x100])
                    .cells("reg-shift", &[2])
                    .cells("reg-io-width", &[4])
                    .cells("clock-frequency", &[1_843_200]);
            });
        }),
        Some(Uart {
            kind: UartKind::Ns16550 {
                register_shift: 2,
                register_width: 4
            },
            region: Region {
                address: 0x1000,
                size: 0x100
            },
            interrupt: None,
            clock_frequency: Some(1_843_200),
        })
    );
    // `stdout-path` to something other than a UART, and to a disabled one: the first enabled UART.
    let fallback = |stdout: &'static str| {
        console(&move |root| {
            root.node("chosen", |chosen| {
                chosen.string("stdout-path", stdout);
            });
            root.node("framebuffer", |_| {});
            root.node("serial@0", |uart| {
                uart.string("compatible", "ns16550")
                    .string("status", "disabled")
                    .cells("reg", &[0, 0, 0, 0x100]);
            });
            root.node("serial@1000", |uart| {
                uart.string("compatible", "arm,pl011")
                    .cells("reg", &[0, 0x1000, 0, 0x1000])
                    .cells("interrupts", &[0, 5, 4]);
            });
        })
        .map(|uart| {
            (
                uart.kind,
                uart.region.address,
                uart.interrupt.map(Interrupt::id),
            )
        })
    };
    assert_eq!(
        fallback("/framebuffer"),
        Some((UartKind::Pl011, 0x1000, Some(37)))
    );
    assert_eq!(
        fallback("/serial@0"),
        Some((UartKind::Pl011, 0x1000, Some(37)))
    );
    // A UART whose registers cannot be decoded, and none at all.
    assert_eq!(
        console(&|root| {
            root.node("serial", |uart| {
                uart.string("compatible", "ns16550a");
            });
        }),
        None
    );
    assert_eq!(console(&|_| {}), None);
}
