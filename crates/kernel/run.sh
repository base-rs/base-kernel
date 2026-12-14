#!/usr/bin/env bash
# Boot a base-kernel image in QEMU: run.sh IMAGE [ARGUMENTS...]
# Kernel parameters go in BASE_KERNEL_PARAMETERS (for example `env=GREETING=hello`). Exits with the program's status.
set -uo pipefail
image="$1"
shift
qemu-system-x86_64 \
	-machine q35 -accel kvm -cpu host \
	-smp "${BASE_KERNEL_CPUS:-1}" -m "${BASE_KERNEL_MEMORY:-512M}" \
	-display none -serial stdio -no-reboot \
	-device isa-debug-exit,iobase=0xf4,iosize=0x04 \
	-kernel "$image" \
	-append "${BASE_KERNEL_PARAMETERS:-} -- $*"
status=$?
# The debug exit device reports status s as 2s + 1.
if [ $((status % 2)) -eq 1 ]; then
	exit $(((status - 1) / 2))
fi
echo "base-kernel: QEMU exited with $status without the program exiting" >&2
exit 1
