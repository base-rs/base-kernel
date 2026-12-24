// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The CPUs, as `/cpus` lists them, and PSCI, by which the kernel starts them and powers the machine off.

use crate::{DeviceTree, Node, Property};
use alloc::vec::Vec;

/// A CPU: its `reg`, which on aarch64 holds its MPIDR's affinity fields (Aff0 to Aff2 in bits 0 to 23, Aff3 in bits 32 to 39), and its `enable-method`, by which it is started, if it has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cpu<'a> {
    pub id: u64,
    pub enable_method: Option<EnableMethod<'a>>,
}

/// How a CPU is started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnableMethod<'a> {
    /// By PSCI's `CPU_ON`.
    Psci,
    /// By writing its entry's address to `release_address`, its `cpu-release-addr`, which it polls, and waking it with `sev`.
    SpinTable { release_address: u64 },
    /// By a method the kernel does not have, or a spin table without its release address: the method's name.
    Other(&'a str),
}

/// PSCI, the firmware's interface for starting CPUs and powering off: how it is called, and the version its `compatible` says it has at least.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Psci {
    pub conduit: Conduit,
    pub version: PsciVersion,
}

/// The instruction PSCI is called by, its `method`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conduit {
    /// `hvc`, to the hypervisor, as virtual machines have it.
    Hvc,
    /// `smc`, to the secure monitor.
    Smc,
}

/// The PSCI version a `compatible` says at least.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PsciVersion {
    /// `arm,psci`: version 0.1, whose functions' IDs the node gives instead of the standard ones.
    V0_1,
    /// `arm,psci-0.2`: the standard functions' IDs, and `PSCI_VERSION` to ask the version by.
    V0_2,
    /// `arm,psci-1.0`.
    V1_0,
}

impl<'a> DeviceTree<'a> {
    /// The CPUs: `/cpus`' children of `device_type` `cpu` whose `reg`, as `/cpus`' `#address-cells` gives it, can be decoded, in the tree's order. A CPU whose `status` is `disabled` is kept: the specification has it waiting to be started by its enable method, as Linux does; one whose `status` begins with `fail` is left out.
    pub fn cpus(&self) -> Vec<Cpu<'a>> {
        self.root()
            .child("cpus")
            .into_iter()
            .flat_map(Node::children)
            .filter(|node| node.device_type() == Some("cpu") && !failed(*node))
            .filter_map(|node| {
                Some(Cpu {
                    id: node.region()?.address,
                    enable_method: node
                        .property("enable-method")
                        .and_then(Property::as_str)
                        .map(|method| enable_method(node, method)),
                })
            })
            .collect()
    }

    /// PSCI: the first enabled node compatible with any of its versions, if its `method` is `hvc` or `smc`.
    pub fn psci(&self) -> Option<Psci> {
        let node = self.enabled_compatible(&["arm,psci-1.0", "arm,psci-0.2", "arm,psci"])?;
        let conduit = match node.property("method")?.as_str()? {
            "hvc" => Conduit::Hvc,
            "smc" => Conduit::Smc,
            _ => return None,
        };
        let version = if node.is_compatible("arm,psci-1.0") {
            PsciVersion::V1_0
        } else if node.is_compatible("arm,psci-0.2") {
            PsciVersion::V0_2
        } else {
            PsciVersion::V0_1
        };
        Some(Psci { conduit, version })
    }
}

/// Whether `node`'s `status` says it failed.
fn failed(node: Node<'_, '_>) -> bool {
    node.property("status")
        .and_then(Property::as_str)
        .is_some_and(|status| status.starts_with("fail"))
}

/// The enable method `method` of the CPU `node`.
fn enable_method<'a>(node: Node<'_, 'a>, method: &'a str) -> EnableMethod<'a> {
    match (
        method,
        node.property("cpu-release-addr").and_then(Property::as_u64),
    ) {
        ("psci", _) => EnableMethod::Psci,
        ("spin-table", Some(release_address)) => EnableMethod::SpinTable { release_address },
        _ => EnableMethod::Other(method),
    }
}
