#!/usr/bin/env bash
# Boot a base-kernel image in QEMU: run.sh IMAGE [ARGUMENTS...]
# Kernel parameters go in BASE_KERNEL_PARAMETERS (for example `env=GREETING=hello ip=10.77.0.2/24`). BASE_KERNEL_TAP names a multiqueue tap device to attach as a virtio-net device, with vhost-net and BASE_KERNEL_QUEUES queue pairs (by default one per CPU, and at least two, which a multiqueue tap device requires). Without it, BASE_KERNEL_USER_NETWORK, if set, attaches a virtio-net device to QEMU's user-mode network, which needs no privileges and assigns addresses by DHCP, with its value's options (such as `hostfwd=tcp:127.0.0.1:17007-:7`). BASE_KERNEL_MONITOR names a Unix socket for QEMU's monitor, through which `system_powerdown` presses the power button. Exits with the program's status, which QEMU's debug exit device reports; with BASE_KERNEL_DEBUG_EXIT=0, without the device, the program's exit powers the machine off through ACPI, and the script exits with QEMU's status, 0 for a clean power-off.
set -uo pipefail
image="$1"
shift
cpus="${BASE_KERNEL_CPUS:-1}"
network=()
if [ -n "${BASE_KERNEL_TAP:-}" ]; then
	queues="${BASE_KERNEL_QUEUES:-$((cpus > 2 ? cpus : 2))}"
	network=(
		-netdev "tap,id=net0,ifname=$BASE_KERNEL_TAP,script=no,downscript=no,vhost=on,queues=$queues"
		-device "virtio-net-pci,netdev=net0,disable-legacy=on,mq=on,vectors=$((2 * queues + 2))"
	)
elif [ -n "${BASE_KERNEL_USER_NETWORK+set}" ]; then
	network=(
		-netdev "user,id=net0${BASE_KERNEL_USER_NETWORK:+,$BASE_KERNEL_USER_NETWORK}"
		-device "virtio-net-pci,netdev=net0,disable-legacy=on"
	)
fi
devices=()
if [ "${BASE_KERNEL_DEBUG_EXIT:-1}" != 0 ]; then
	devices+=(-device isa-debug-exit,iobase=0xf4,iosize=0x04)
fi
if [ -n "${BASE_KERNEL_MONITOR:-}" ]; then
	devices+=(-monitor "unix:$BASE_KERNEL_MONITOR,server,nowait")
fi
qemu-system-x86_64 \
	-machine q35 -accel kvm -cpu host \
	-smp "$cpus" -m "${BASE_KERNEL_MEMORY:-512M}" \
	-display none -serial stdio -no-reboot \
	"${devices[@]}" \
	"${network[@]}" \
	-kernel "$image" \
	-append "${BASE_KERNEL_PARAMETERS:-} -- $*"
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
