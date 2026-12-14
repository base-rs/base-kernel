#!/usr/bin/env bash
# Boot our kernel's examples in QEMU and check their exit statuses: test.sh [--release]
# Requires rustup's `cargo` on the PATH.
set -uo pipefail
cd "$(dirname "$0")"
failures=0

# expect STATUS CPUS PACKAGE EXAMPLE [ARGUMENTS...]
expect() {
	local status="$1" cpus="$2" package="$3" example="$4"
	shift 4
	local output
	output=$(BASE_KERNEL_CPUS="$cpus" BASE_KERNEL_PARAMETERS="env=GREETING=hello" timeout 120 cargo run -q ${PROFILE:-} -p "$package" --example "$example" -- "$@" 2>&1)
	local actual=$?
	if [ "$actual" -eq "$status" ]; then
		echo "ok   $example on $cpus CPUs: status $actual"
	else
		echo "FAIL $example on $cpus CPUs: status $actual, expected $status"
		echo "$output" | tail -20 | sed 's/^/     /'
		failures=$((failures + 1))
	fi
}

PROFILE="${1:-}"
expect 0 1 kernel hello first second
expect 0 4 kernel hello
for cpus in 1 2 4 8; do
	expect 0 "$cpus" kernel threads
done
expect 70 2 kernel overflow
for cpus in 1 4 8; do
	expect 0 "$cpus" base-kernel smoke
done
[ "$failures" -eq 0 ]
