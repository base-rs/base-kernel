#!/usr/bin/env bash
# Run the conformance suites in `tests/conformance.rs` in QEMU, one boot per case, because the target aborts on panic: conformance.sh [--release] [FILTER]
# Requires rustup's `cargo` on the PATH.
set -uo pipefail
cd "$(dirname "$0")"

PROFILE=""
if [ "${1:-}" = "--release" ]; then
	PROFILE="--release"
	shift
fi
FILTER="${1:-}"
TIMEOUT="${CONFORMANCE_TIMEOUT:-60}"

# `cargo test` boots the test binary through `crates/system/run.sh`, passing libtest's arguments as the program's.
test_case() {
	BASE_KERNEL_CPUS="${BASE_KERNEL_CPUS:-2}" timeout "$TIMEOUT" \
		cargo test -q $PROFILE --target x86_64-unknown-hermit --test conformance -- "$@" 2>&1
}

cargo test -q $PROFILE --target x86_64-unknown-hermit --test conformance --no-run 2>/dev/null || {
	echo "FAIL the conformance tests do not build"
	exit 1
}
mapfile -t CASES < <(test_case --list | sed -n 's/^\(.*\): test$/\1/p' | tr -d '\r' | grep -- "$FILTER")

passed=0
failed=()
for case in "${CASES[@]}"; do
	output=$(test_case "$case" --exact --test-threads=1 --nocapture)
	if grep -q "test result: ok. 1 passed" <<<"$output"; then
		passed=$((passed + 1))
		echo "ok   $case"
	else
		failed+=("$case")
		reason=$(grep -m1 -A1 "panicked at" <<<"$output" | tr -d "\r" | paste -sd " " || true)
		[ -z "$reason" ] && reason=$(tail -3 <<<"$output" | paste -sd " ")
		echo "FAIL $case: $reason"
	fi
done

echo "${passed} passed, ${#failed[@]} failed, of ${#CASES[@]} cases."
[ ${#CASES[@]} -gt 0 ] && [ ${#failed[@]} -eq 0 ]
