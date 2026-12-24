#!/usr/bin/env bash
# Boot a base-kernel image in QEMU, Cloud Hypervisor or Firecracker: run.sh IMAGE [ARGUMENTS...]
# Kernel parameters go in BASE_KERNEL_PARAMETERS (for example `env=GREETING=hello ip=10.77.0.2/24`). BASE_KERNEL_TAP names a multiqueue tap device to attach as a virtio-net device, with vhost-net under QEMU, and BASE_KERNEL_QUEUES queue pairs (by default one per CPU, and at least two, which a multiqueue tap device requires); under Firecracker, a tap device of one queue, for its device's one queue pair. Without it, BASE_KERNEL_USER_NETWORK, if set, attaches a virtio-net device to QEMU's user-mode network, which needs no privileges and assigns addresses by DHCP, with its value's options (such as `hostfwd=tcp:127.0.0.1:17007-:7`). BASE_KERNEL_NET_OPTIONS adds QEMU's options to the virtio-net device (such as `host_tso4=off`, or `mrg_rxbuf=off`). BASE_KERNEL_MONITOR names a Unix socket for QEMU's monitor, through which `system_powerdown` presses the power button. Exits with the program's status, which QEMU's debug exit device reports; with BASE_KERNEL_DEBUG_EXIT=0, without the device, the program's exit powers the machine off through ACPI, and the script exits with QEMU's status, 0 for a clean power-off. Under QEMU, BASE_KERNEL_MACHINE chooses the machine, q35 unless it is given (`pc`, i440FX, has no MCFG, as GCP's machines have none), BASE_KERNEL_VIRTIO makes the virtio-net device `transitional` or `legacy`, as GCP's is, rather than `modern`, and BASE_KERNEL_CPU_FEATURES adds to `-cpu host` (for example `-tsc-deadline`, as GCP's E2 machines lack it). BASE_KERNEL_PROCESSOR_POWER_MANAGEMENT, if set, gives the guest the processor's power management (`-overcommit cpu-pm=on`): MWAIT, which the kernel then idles in, and HLT and PAUSE without exits to KVM, as some clouds' machines have them.
set -uo pipefail
image="$1"
shift
# How many CPUs; under QEMU alone, any of its `-smp` forms too, such as `4,threads=2` for two threads a core, which the other monitors, and the tap device's count of queues, do not take.
cpus="${BASE_KERNEL_CPUS:-1}"
# Exit with the program's status as the kernel printed it in OUTPUT, for monitors without a debug exit device, or 125 if it did not, as when MONITOR failed.
report_status() {
	local output="$1" monitor="$2" status
	status=$(tr -d '\r' <"$output" | sed -n 's/^base-kernel: exit status \(-\{0,1\}[0-9][0-9]*\)$/\1/p' | tail -1)
	if [ -z "$status" ]; then
		echo "base-kernel: $monitor exited without the program exiting" >&2
		exit 125
	fi
	# Of eight bits, as a process's status on Linux: -1 is 255.
	exit $((status & 255))
}
vmm="${BASE_KERNEL_VMM:-qemu}"
if [ "$vmm" != qemu ] && [ "${BASE_KERNEL_BOOT:-pvh}" != pvh ]; then
	echo "base-kernel: $vmm boots images by PVH alone; BASE_KERNEL_BOOT=${BASE_KERNEL_BOOT} is for QEMU" >&2
	exit 125
fi
if [ "$vmm" != qemu ] && [ -z "${BASE_KERNEL_TAP:-}" ] && [ -n "${BASE_KERNEL_USER_NETWORK+set}" ]; then
	echo "base-kernel: $vmm has no user-mode network; use BASE_KERNEL_TAP" >&2
	exit 125
fi
# An aarch64 image (its ELF machine, at byte 18, is 183, EM_AARCH64) boots under QEMU alone so far (below); Cloud Hypervisor and Firecracker, which boot the same Image on an aarch64 host, are still to come.
aarch64=""
if [ "$(od -An -tu2 -j18 -N2 "$image" | tr -d ' ')" = 183 ]; then
	aarch64=1
	if [ "$vmm" != qemu ]; then
		echo "base-kernel: aarch64 images boot under QEMU alone so far" >&2
		exit 125
	fi
fi
# Cloud Hypervisor (BASE_KERNEL_VMM=cloud-hypervisor, its binary BASE_KERNEL_CLOUD_HYPERVISOR or `cloud-hypervisor`): the same PVH image, with its virtio-net device on BASE_KERNEL_TAP; it has no debug exit device and no user-mode network, so the status is the one the kernel prints as it exits.
if [ "$vmm" = cloud-hypervisor ]; then
	network=()
	if [ -n "${BASE_KERNEL_TAP:-}" ]; then
		queues="${BASE_KERNEL_QUEUES:-$((cpus > 2 ? cpus : 2))}"
		network=(--net "tap=$BASE_KERNEL_TAP,mac=52:54:00:12:34:56,num_queues=$((2 * queues))")
	fi
	output=$(mktemp)
	trap 'rm -f "$output"' EXIT
	"${BASE_KERNEL_CLOUD_HYPERVISOR:-cloud-hypervisor}" \
		--kernel "$image" --cmdline "${BASE_KERNEL_PARAMETERS:-} -- $*" \
		--cpus "boot=$cpus" --memory "size=${BASE_KERNEL_MEMORY:-512M}" \
		--serial tty --console off \
		"${network[@]}" | tee "$output"
	report_status "$output" "Cloud Hypervisor"
fi
# Firecracker (BASE_KERNEL_VMM=firecracker, its binary BASE_KERNEL_FIRECRACKER or `firecracker`): the same PVH image, its devices on PCI (`--enable-pci`), with a single-queue virtio-net device on BASE_KERNEL_TAP, which must not be a multiqueue tap device; it stops when the kernel resets the machine, having printed the status.
if [ "$vmm" = firecracker ]; then
	output=$(mktemp)
	config=$(mktemp)
	trap 'rm -f "$output" "$config"' EXIT
	# Whole megabytes or gigabytes, as QEMU's `-m` takes them, checked before any arithmetic, so that a bad value fails here rather than falling through to QEMU.
	memory="${BASE_KERNEL_MEMORY:-512M}"
	case "$memory" in
	*[!0-9MG]* | [MG]* | *[MG]?* | "") memory=bad ;;
	*G) memory=$((10#${memory%G} * 1024)) ;;
	*M) memory=$((10#${memory%M})) ;;
	*) memory=$((10#$memory)) ;;
	esac
	if [ "$memory" = bad ]; then
		echo "base-kernel: BASE_KERNEL_MEMORY=${BASE_KERNEL_MEMORY:-} is not whole megabytes or gigabytes (512M, 2G) for Firecracker" >&2
		exit 125
	fi
	# A JSON string's contents: control characters, such as tabs, as spaces, at which the kernel splits words anyway, and quotes and backslashes escaped.
	json() {
		printf '%s' "$1" | tr '\000-\037' ' ' | sed 's/[\\"]/\\&/g'
	}
	# Firecracker panics on a command line that begins with a space.
	cmdline=$(json "${BASE_KERNEL_PARAMETERS:-} -- $*")
	cmdline="${cmdline#"${cmdline%%[! ]*}"}"
	interfaces="[]"
	if [ -n "${BASE_KERNEL_TAP:-}" ]; then
		interfaces='[{"iface_id": "eth0", "host_dev_name": "'"$(json "$BASE_KERNEL_TAP")"'", "guest_mac": "52:54:00:12:34:56"}]'
	fi
	cat >"$config" <<-EOF
		{
		  "boot-source": {"kernel_image_path": "$(json "$(realpath "$image")")", "boot_args": "$cmdline"},
		  "machine-config": {"vcpu_count": $cpus, "mem_size_mib": $memory},
		  "drives": [],
		  "network-interfaces": $interfaces
		}
	EOF
	# Errors alone: its warnings include one for every exit, at the debug exit device's port, which it does not have.
	"${BASE_KERNEL_FIRECRACKER:-firecracker}" --no-api --enable-pci --config-file "$config" --level Error | tee "$output"
	report_status "$output" Firecracker
fi
# Every other monitor's block exits: reaching here otherwise is a misspelt monitor, or a block that failed, which must not quietly run QEMU instead.
if [ "$vmm" != qemu ]; then
	echo "base-kernel: no such virtual machine monitor, or it could not be configured: $vmm (qemu, cloud-hypervisor or firecracker)" >&2
	exit 125
fi
network=()
# A modern virtio-net device; or, as BASE_KERNEL_VIRTIO says, a transitional one, offering the legacy interface too, or a legacy one alone, as GCP's is.
case "${BASE_KERNEL_VIRTIO:-modern}" in
modern) interfaces="disable-legacy=on" ;;
transitional) interfaces="disable-legacy=off" ;;
legacy) interfaces="disable-legacy=off,disable-modern=on" ;;
*) echo "run.sh: BASE_KERNEL_VIRTIO is modern, transitional or legacy" >&2; exit 2 ;;
esac
if [ -n "${BASE_KERNEL_TAP:-}" ]; then
	queues="${BASE_KERNEL_QUEUES:-$((cpus > 2 ? cpus : 2))}"
	network=(
		-netdev "tap,id=net0,ifname=$BASE_KERNEL_TAP,script=no,downscript=no,vhost=on,queues=$queues"
		-device "virtio-net-pci,netdev=net0,$interfaces,mq=on,vectors=$((2 * queues + 2))${BASE_KERNEL_NET_OPTIONS:+,$BASE_KERNEL_NET_OPTIONS}"
	)
elif [ -n "${BASE_KERNEL_USER_NETWORK+set}" ]; then
	network=(
		-netdev "user,id=net0${BASE_KERNEL_USER_NETWORK:+,$BASE_KERNEL_USER_NETWORK}"
		-device "virtio-net-pci,netdev=net0,$interfaces${BASE_KERNEL_NET_OPTIONS:+,$BASE_KERNEL_NET_OPTIONS}"
	)
fi
# uefi_boot NAME CODE VARIABLES UEFI_TARGET KERNEL COMMAND_LINE CANDIDATES...: set `boot` to QEMU's options for booting KERNEL as the clouds do, through UEFI firmware, CODE and VARIABLES, or the first of CANDIDATES, each `CODE:VARIABLES`, where distributions install them, from a disk image that base-kernel's loader, built for UEFI_TARGET, starts KERNEL from with COMMAND_LINE (crates/boot, crates/image), on virtio-scsi, as GCP's persistent disks are; the firmware's variables a copy of VARIABLES of the boot's own.
uefi_boot() {
	local name="$1" code="$2" variables="$3" uefi_target="$4" kernel="$5" line="$6" candidate root target
	shift 6
	if [ -z "$code" ]; then
		for candidate in "$@"; do
			if [ -r "${candidate%%:*}" ] && [ -r "${candidate#*:}" ]; then
				code="${candidate%%:*}" variables="${candidate#*:}"
				break
			fi
		done
	fi
	if [ -z "$code" ] || [ -z "$variables" ]; then
		echo "base-kernel: no $name firmware found; set BASE_KERNEL_${name}_CODE and BASE_KERNEL_${name}_VARS" >&2
		exit 125
	fi
	root="$(cd "$(dirname "$0")/../.." && pwd)"
	# Wherever Cargo builds, as its configuration may say.
	target=$("${CARGO:-cargo}" metadata --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
	disk=$(mktemp)
	nvram=$(mktemp)
	trap 'rm -f "$disk" "$nvram" "${flat:-}" "${output:-}"' EXIT
	cp "$variables" "$nvram"
	"${CARGO:-cargo}" build -q --manifest-path "$root/Cargo.toml" -p base-kernel-boot --target "$uefi_target" || exit 125
	"${CARGO:-cargo}" run -q --manifest-path "$root/Cargo.toml" -p base-kernel-image -- \
		--loader "$target/$uefi_target/debug/base-kernel-boot.efi" --kernel "$kernel" \
		--command-line "$line" --output "$disk" || exit 125
	boot=(
		-drive "if=pflash,format=raw,readonly=on,file=$code"
		-drive "if=pflash,format=raw,file=$nvram"
		-device virtio-scsi-pci,id=scsi0
		-drive "if=none,id=disk0,format=raw,file=$disk"
		-device scsi-hd,drive=disk0,bus=scsi0.0
	)
}
# An aarch64 image: flattened to a Linux arm64 Image (BASE_KERNEL_OBJCOPY, or `llvm-objcopy`, or the toolchain's), which QEMU's `virt` machine boots with a GICv3, under KVM on an aarch64 host and emulated elsewhere, with the network device above, or none, rather than QEMU's default, whose option ROM a QEMU installed without its recommended packages lacks, and vhost-net only under KVM; the machine has no debug exit device, so the status is the one the console says. With BASE_KERNEL_BOOT=uefi, the Image boots as on GCP's Axion machines, through UEFI firmware (AAVMF, from BASE_KERNEL_AAVMF_CODE and BASE_KERNEL_AAVMF_VARS, or where distributions install it) and base-kernel's loader, the machine described by ACPI's tables rather than a device tree (`uefi_boot`).
if [ -n "$aarch64" ]; then
	flat=$(mktemp)
	output=$(mktemp)
	trap 'rm -f "$flat" "$output"' EXIT
	# The toolchain's own, from rustup's `llvm-tools`, where there is no `llvm-objcopy` on the PATH.
	objcopy="${BASE_KERNEL_OBJCOPY:-$(command -v llvm-objcopy || echo "$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-objcopy")}"
	"$objcopy" -O binary "$image" "$flat" || exit 125
	if [ "$(uname -m)" = aarch64 ] && [ -w /dev/kvm ]; then
		accelerator=(-accel kvm -cpu host)
	else
		# A Neoverse N2, an Armv9.0 core as Axion's Neoverse V2 is, rather than `max`, whose newer features Ubuntu's AAVMF of 2025.11 stops at; with QEMU's own pointer authentication, as emulating the architecture's QARMA is slow.
		accelerator=(-accel tcg -cpu neoverse-n2,pauth-impdef=on)
		network=("${network[@]/vhost=on/vhost=off}")
	fi
	# No option ROM, which only firmware would run, and which a QEMU installed without its recommended packages lacks.
	network=("${network[@]/virtio-net-pci,/virtio-net-pci,romfile=,}")
	[ ${#network[@]} -gt 0 ] || network=(-nic none)
	monitor=()
	if [ -n "${BASE_KERNEL_MONITOR:-}" ]; then
		monitor=(-monitor "unix:$BASE_KERNEL_MONITOR,server,nowait")
	fi
	boot=(-kernel "$flat" -append "${BASE_KERNEL_PARAMETERS:-} -- $*")
	if [ "${BASE_KERNEL_BOOT:-pvh}" = uefi ]; then
		uefi_boot AAVMF "${BASE_KERNEL_AAVMF_CODE:-}" "${BASE_KERNEL_AAVMF_VARS:-}" aarch64-unknown-uefi "$flat" "${BASE_KERNEL_PARAMETERS:-} -- $*" \
			/usr/share/edk2/aarch64/QEMU_EFI.fd:/usr/share/edk2/aarch64/QEMU_VARS.fd \
			/usr/share/AAVMF/AAVMF_CODE.fd:/usr/share/AAVMF/AAVMF_VARS.fd
	fi
	qemu-system-aarch64 \
		-machine virt,gic-version=3 "${accelerator[@]}" \
		-smp "$cpus" -m "${BASE_KERNEL_MEMORY:-512M}" \
		-display none -serial stdio -no-reboot \
		"${monitor[@]}" \
		"${network[@]}" \
		"${boot[@]}" | tee "$output"
	report_status "$output" QEMU
fi
devices=()
if [ "${BASE_KERNEL_DEBUG_EXIT:-1}" != 0 ]; then
	devices+=(-device isa-debug-exit,iobase=0xf4,iosize=0x04)
fi
if [ -n "${BASE_KERNEL_MONITOR:-}" ]; then
	devices+=(-monitor "unix:$BASE_KERNEL_MONITOR,server,nowait")
fi
# Booting: by PVH, QEMU loading the image itself; or, with BASE_KERNEL_BOOT=uefi, as the clouds boot, through UEFI firmware (OVMF, from BASE_KERNEL_OVMF_CODE and BASE_KERNEL_OVMF_VARS, or where distributions install it) and base-kernel's loader (`uefi_boot`).
boot=(-kernel "$image" -append "${BASE_KERNEL_PARAMETERS:-} -- $*")
if [ "${BASE_KERNEL_BOOT:-pvh}" = uefi ]; then
	uefi_boot OVMF "${BASE_KERNEL_OVMF_CODE:-}" "${BASE_KERNEL_OVMF_VARS:-}" x86_64-unknown-uefi "$image" "${BASE_KERNEL_PARAMETERS:-} -- $*" \
		/usr/share/edk2/x64/OVMF_CODE.4m.fd:/usr/share/edk2/x64/OVMF_VARS.4m.fd \
		/usr/share/OVMF/OVMF_CODE_4M.fd:/usr/share/OVMF/OVMF_VARS_4M.fd \
		/usr/share/edk2/ovmf/OVMF_CODE.fd:/usr/share/edk2/ovmf/OVMF_VARS.fd \
		/usr/share/OVMF/OVMF_CODE.fd:/usr/share/OVMF/OVMF_VARS.fd
fi
qemu-system-x86_64 \
	-machine "${BASE_KERNEL_MACHINE:-q35}" -accel kvm -cpu "host${BASE_KERNEL_CPU_FEATURES:+,$BASE_KERNEL_CPU_FEATURES}" \
	-smp "$cpus" -m "${BASE_KERNEL_MEMORY:-512M}" ${BASE_KERNEL_PROCESSOR_POWER_MANAGEMENT:+-overcommit cpu-pm=on} \
	-display none -serial stdio -no-reboot \
	"${devices[@]}" \
	"${network[@]}" \
	"${boot[@]}"
status=$?
if [ "${BASE_KERNEL_DEBUG_EXIT:-1}" = 0 ]; then
	exit "$status"
fi
# The kernel reports status s through the debug exit device as 2s + 3 (see `exit.rs`); other statuses are QEMU's own.
if [ $((status % 2)) -eq 1 ] && [ "$status" -ge 3 ]; then
	exit $(((status - 3) / 2))
fi
echo "base-kernel: QEMU exited with $status without the program exiting" >&2
exit 125
