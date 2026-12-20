#!/usr/bin/env bash
# Echo TCP through a lossy path to Linux, without privileges: unshare -rn bench/lossy.sh [--release]
#
# Inside a user and network namespace, boot the `network` example on a tap device of its own; once it answers, delay the frames sent to it by 5 ms and lose 1% of them (netem), and lose 1% of the frames it sends (an ingress drop); then echo 16 MiB through it, which must come back intact. Prints how long that took, and Linux's TCP counters for the namespace, which count this test's connection alone. Set LOSSY_SEED to choose netem's losses, and BASE_KERNEL_FEATURES to add cargo's arguments for the image.
set -euo pipefail
cd "$(dirname "$0")/.."
profile="${1:-}"
tap=bklossy0
# Cargo's arguments for the image, such as a platform's features, from BASE_KERNEL_FEATURES.
features="${BASE_KERNEL_FEATURES:-}"
ip link set lo up
# Firecracker's device has one queue pair, and opens a tap device of one queue.
queues=multi_queue
[ "${BASE_KERNEL_VMM:-}" != firecracker ] || queues=""
ip tuntap add dev "$tap" mode tap $queues
ip addr add 10.79.0.1/24 dev "$tap"
ip link set "$tap" up
log=$(mktemp)
# A session of its own, so that QEMU stops with the rest when the echo is done.
BASE_KERNEL_CPUS=2 BASE_KERNEL_TAP="$tap" BASE_KERNEL_PARAMETERS="ip=10.79.0.2/24" \
	setsid cargo boot -q $profile $features --example network -- 300 >"$log" 2>&1 &
vm=$!
stop() {
	kill -TERM -- -"$vm" 2>/dev/null || true
	while kill -0 -- -"$vm" 2>/dev/null; do
		sleep 0.1
	done
	rm -f "$log"
}
trap stop EXIT
for _ in $(seq 1 1200); do
	grep -q "answering" "$log" && break
	sleep 0.1
done
grep -q "answering" "$log" || { cat "$log"; exit 1; }
tc qdisc add dev "$tap" root netem delay 5ms loss 1% seed "${LOSSY_SEED:-1}"
tc qdisc add dev "$tap" ingress
tc filter add dev "$tap" ingress matchall action gact pass random netrand drop 100
python3 -I bench/bulk_echo.py 10.79.0.2 $((16 << 20))
nstat -az 2>/dev/null | awk '$2 > 0 && $1 ~ /RetransSegs|Recovery|Timeouts|SACKDiscard|Reneging|LossProbes$/ {printf "%s %s, ", $1, $2} END {print ""}' | sed 's/TcpExt//g; s/, $//'
