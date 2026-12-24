// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Relink images when aarch64's linker script changes: the script is an input of every aarch64 image's link (`.cargo/config.toml`), which cargo does not otherwise know of. And the x86_64-only capabilities, the legacy PCI configuration ports and virtio's legacy transport, as configurations that hold only where an x86_64 image asks for them (`pci_ports`, `virtio_legacy`), so that the features that ask for them, such as the default `all-platforms` and `platform-gce`, build for aarch64 too, where they do nothing; and the memory-mapped configuration space (`pci_ecam`), where an image asks for it, and on aarch64 always, which has no other way to reach PCI.

fn main() {
    println!("cargo::rerun-if-changed=src/arch/aarch64/link.ld");
    println!("cargo::rustc-check-cfg=cfg(pci_ports)");
    println!("cargo::rustc-check-cfg=cfg(virtio_legacy)");
    println!("cargo::rustc-check-cfg=cfg(pci_ecam)");
    let x86_64 = std::env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|arch| arch == "x86_64");
    if !x86_64 || std::env::var_os("CARGO_FEATURE_PCI_ECAM").is_some() {
        println!("cargo::rustc-cfg=pci_ecam");
    }
    if x86_64 && std::env::var_os("CARGO_FEATURE_PCI_PORTS").is_some() {
        println!("cargo::rustc-cfg=pci_ports");
    }
    if x86_64 && std::env::var_os("CARGO_FEATURE_VIRTIO_LEGACY").is_some() {
        println!("cargo::rustc-cfg=virtio_legacy");
    }
}
