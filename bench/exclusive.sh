#!/usr/bin/env bash
# Run the `exclusive` example as a proxy between clients and an echo server on Linux (bench/exclusive.py): unshare -rn bench/exclusive.sh [--release] [ipv6|fewer]
#
# It runs in a user and network namespace, on a tap device of its own, and needs no privileges. The machine has four CPUs and four queue pairs. A tap device cannot use the shards' key, so many packets arrive on another owner's queue pair and have to be forwarded.
#
# By default it uses IPv4. With `ipv6` it uses IPv6, with an address from a prefix that bench/advertise.py advertises as a router would: shard 0 configures the address, and the other owners must get it too. With `fewer`, `queues=2` leaves two owners on the four CPUs.
set -euo pipefail
cd "$(dirname "$0")/.."
profile=""
mode=ipv4
for argument in "$@"; do
	case "$argument" in
	--release) profile=--release ;;
	ipv6 | fewer) mode=$argument ;;
	*) echo "usage: bench/exclusive.sh [--release] [ipv6|fewer]" >&2; exit 2 ;;
	esac
done
tap=bkexclusive
owners=4 requests=128
ip link set lo up
ip tuntap add dev "$tap" mode tap multi_queue
# Make this end's IPv6 address usable at once, so that the echo server can listen on it.
sysctl -qw "net.ipv6.conf.$tap.accept_dad=0"
ip addr add 10.81.0.1/24 dev "$tap"
ip addr add 2001:db8:3::1/64 dev "$tap"
ip link set "$tap" up
parameters="ip=10.81.0.2/24 ipv6=off"
host=10.81.0.1 guest=10.81.0.2 peer=10.81.0.1:7008
case "$mode" in
ipv6)
	# The guest's address is the advertised prefix with an interface ID from QEMU's default MAC address, 52:54:00:12:34:56.
	parameters="ip=10.81.0.2/24"
	host=2001:db8:3::1 guest=2001:db8:3:0:5054:ff:fe12:3456 peer="[2001:db8:3::1]:7008"
	;;
fewer)
	parameters="$parameters queues=2"
	owners=2
	;;
esac
log=$(mktemp -d)
python3 -I bench/exclusive.py "$host" "$guest" "$owners" "$requests" >"$log/peer" 2>&1 &
peer_process=$!
vm=""
stop() {
	kill "$peer_process" 2>/dev/null || true
	if [ -n "$vm" ]; then
		kill -TERM -- -"$vm" 2>/dev/null || true
		while kill -0 -- -"$vm" 2>/dev/null; do
			sleep 0.1
		done
	fi
	rm -rf "$log"
}
trap stop EXIT
# If test.sh times out while we wait, run the exit trap to stop QEMU in its own session.
trap 'exit 1' HUP INT TERM
# The guest connects as soon as it boots. Wait for the echo server to listen first.
until grep -q "^listening on " "$log/peer" 2>/dev/null; do
	if ! kill -0 "$peer_process" 2>/dev/null; then
		cat "$log/peer"
		exit 1
	fi
	sleep 0.1
done
# In a session of its own, so that `stop` ends QEMU as well.
BASE_KERNEL_CPUS=4 BASE_KERNEL_QUEUES=4 BASE_KERNEL_TAP="$tap" BASE_KERNEL_PARAMETERS="$parameters" \
	setsid cargo boot -q $profile -p base-kernel-system --example exclusive -- "$peer" "$requests" >"$log/guest" 2>&1 &
vm=$!
# The guest may miss an advertisement while it boots. Repeat it until a worker connects.
while [ "$mode" = ipv6 ] && kill -0 "$vm" 2>/dev/null && ! grep -q "is connected" "$log/guest" 2>/dev/null; do
	python3 -I bench/advertise.py "$tap" 2001:db8:3:: 2>/dev/null || true
	sleep 0.5
done
if ! wait "$vm" || ! grep -q "^exclusive: ok ($owners owners, $requests records)" "$log/guest"; then
	echo "the guest failed"
	cat "$log/guest"
	cat "$log/peer"
	exit 1
fi
if ! wait "$peer_process" || ! grep -q "^verified $requests records" "$log/peer"; then
	echo "the Linux side failed"
	cat "$log/peer"
	exit 1
fi
grep -E "^(base-kernel: network|exclusive:)" "$log/guest"
grep "^verified" "$log/peer"
