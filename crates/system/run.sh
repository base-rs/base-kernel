#!/usr/bin/env bash
# Boot a base-kernel image in QEMU: run.sh IMAGE [ARGUMENTS...]
# Kernel parameters go in BASE_KERNEL_PARAMETERS (for example `env=GREETING=hello ip=10.77.0.2/24`). BASE_KERNEL_TAP names a multiqueue tap device to attach as a virtio-net device, with vhost-net and BASE_KERNEL_QUEUES queue pairs (by default one per CPU, and at least two, which a multiqueue tap device requires). Exits with the program's status.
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
fi
qemu-system-x86_64 \
	-machine q35 -accel kvm -cpu host \
	-smp "$cpus" -m "${BASE_KERNEL_MEMORY:-512M}" \
	-display none -serial stdio -no-reboot \
	-device isa-debug-exit,iobase=0xf4,iosize=0x04 \
	"${network[@]}" \
	-kernel "$image" \
	-append "${BASE_KERNEL_PARAMETERS:-} -- $*"
status=$?
# The kernel reports status s through the debug exit device as 2s + 3 (see `exit.rs`); other statuses are QEMU's own.
if [ $((status % 2)) -eq 1 ] && [ "$status" -ge 3 ]; then
	exit $(((status - 3) / 2))
fi
echo "base-kernel: QEMU exited with $status without the program exiting" >&2
exit 125
