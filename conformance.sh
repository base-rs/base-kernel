#!/usr/bin/env bash
# Run the conformance suites in `tests/conformance.rs` under QEMU, one boot per case, because Hermit aborts on panic.
#
# Usage: HERMIT_LOADER=path/to/hermit-loader-x86_64-multiboot ./conformance.sh [filter]
# Requires rustup's `cargo` on the PATH, so that the kernel's build honors its own toolchain file.
# Set HERMIT_MANIFEST_DIR to a Hermit kernel checkout to build the kernel from it, such as one with `patches/` applied.

set -euo pipefail
cd "$(dirname "$0")"

: "${HERMIT_LOADER:?set HERMIT_LOADER to the Hermit loader (hermit-loader-x86_64-multiboot)}"
FILTER="${1:-}"
TIMEOUT="${CONFORMANCE_TIMEOUT:-60}"
LOGS="target/conformance"

# The suites run against `HermitSelector`: build with the `hermit` feature in a target directory of its own, with an empty `RUSTFLAGS`, which replaces `.cargo/config.toml`'s flags for our kernel, since Hermit's loader needs position-independent images.
export RUSTFLAGS=""
export CARGO_TARGET_DIR="target/hermit"
mkdir -p "$LOGS"

# The `hermit` build script shares one kernel build directory between kernel sources and does not watch `HERMIT_MANIFEST_DIR`, so a kernel built from other sources would be reused. Rebuild it whenever another source is selected.
if [ -n "${HERMIT_MANIFEST_DIR:-}" ]; then
	rm -rf target/hermit/x86_64-unknown-hermit/debug/hermit-kernel
	cargo clean -p hermit --target x86_64-unknown-hermit >/dev/null 2>&1
fi

# Hermit's loopback device, addressed by the kernel command line, carries the suites' loopback connections.
TEST=$(cargo test --no-run --no-default-features --features hermit --target x86_64-unknown-hermit --test conformance \
	--message-format=json 2>/dev/null |
	python3 -I -c 'import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if message.get("reason") == "compiler-artifact" and message.get("executable") and message["target"]["name"] == "conformance":
        print(message["executable"])')

boot() {
	timeout "$TIMEOUT" qemu-system-x86_64 -accel kvm -cpu host -smp 2 -m 512M \
		-display none -serial "file:$1" \
		-device isa-debug-exit,iobase=0xf4,iosize=0x04 \
		-kernel "$HERMIT_LOADER" -initrd "$TEST" \
		-append "ip=127.0.0.1/8 -- $2" || true
}

boot "$LOGS/list.log" "--list"
mapfile -t CASES < <(sed -n 's/^\(.*\): test$/\1/p' "$LOGS/list.log" | tr -d '\r' | grep -- "$FILTER")

passed=0
failed=()
for case in "${CASES[@]}"; do
	log="$LOGS/${case//::/-}.log"
	# Hermit aborts on panic, before libtest would print captured output, so nothing is captured.
	boot "$log" "$case --exact --test-threads=1 --nocapture"
	if grep -q "test result: ok. 1 passed" "$log"; then
		passed=$((passed + 1))
		echo "pass  $case"
	else
		failed+=("$case")
		reason=$(grep -m1 -A1 "panicked at" "$log" | tr -d "\r" | paste -sd " " || true)
		[ -z "$reason" ] && reason="no result within ${TIMEOUT}s"
		echo "FAIL  $case: $reason"
	fi
done

echo
echo "${passed} passed, ${#failed[@]} failed, of ${#CASES[@]} cases. Logs: $LOGS"
[ ${#failed[@]} -eq 0 ]
