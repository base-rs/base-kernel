#!/usr/bin/env bash
# Configure IPv6 against Linux, without privileges: unshare -rn bench/ipv6.sh [--release] [fixed|ipv6-only]
#
# Inside a user and network namespace, boot the `network` example on a tap device of its own, on four CPUs, so that neighbor discovery crosses shards. By default, advertise a prefix to it as a router would (bench/advertise.py), and wait for it to take an address in the prefix; with `fixed`, boot it with IPv4 off and an IPv6 address and router given by hand instead (`ip=off ipv6=2001:db8:1::5/64 gateway6=2001:db8:1::1`), and check that IPv4 goes unanswered; with `ipv6-only`, the same with an image built without IPv4 (`--no-default-features --features all-platforms`), and no `ip=`. Then ping it at its address and its link-local address, and echo UDP and TCP through its dual-stack sockets over IPv6, and, unless it is off, over IPv4. BASE_KERNEL_FEATURES adds cargo's arguments for the image, such as a platform's features.
set -euo pipefail
cd "$(dirname "$0")/.."
profile=""
mode=autoconfigured
# Cargo's arguments for the image: BASE_KERNEL_FEATURES's, such as a platform's features; for ipv6-only, every platform's capabilities without IPv4, unless BASE_KERNEL_FEATURES gives others, which must leave IPv4 out too, as a platform's profile, which has IPv4, cannot.
features="${BASE_KERNEL_FEATURES:-}"
for argument in "$@"; do
	case "$argument" in
	--release) profile=--release ;;
	fixed) mode=fixed ;;
	ipv6-only) mode=fixed features="${BASE_KERNEL_FEATURES:---no-default-features --features all-platforms}" ;;
	*) echo "usage: bench/ipv6.sh [--release] [fixed|ipv6-only]" >&2; exit 2 ;;
	esac
done
tap=bkipv6
ip link set lo up
# Firecracker's device has one queue pair, and opens a tap device of one queue.
queues=multi_queue
[ "${BASE_KERNEL_VMM:-}" != firecracker ] || queues=""
ip tuntap add dev "$tap" mode tap $queues
# This end's link-local address is usable at once, so that the advertisement can go as soon as the guest is up.
sysctl -qw "net.ipv6.conf.$tap.accept_dad=0"
ip addr add 10.80.0.1/24 dev "$tap"
ip addr add 2001:db8:1::1/64 dev "$tap"
ip link set "$tap" up
# The guest's link-local address comes from QEMU's default link address, 52:54:00:12:34:56; its other address from the advertised prefix and the same, or is given.
link_local=fe80::5054:ff:fe12:3456
if [ "$mode" = fixed ]; then
	parameters="ipv6=2001:db8:1::5/64 gateway6=2001:db8:1::1"
	# An image with IPv4 is told to turn it off; one without has it off already.
	[ -n "$features" ] || parameters="ip=off $parameters"
	global=2001:db8:1::5
	expected="IPv6 $link_local, $global via 2001:db8:1::1"
else
	parameters="ip=10.80.0.2/24"
	global=2001:db8:1:0:5054:ff:fe12:3456
	expected="IPv6 $link_local, $global via fe80::[0-9a-f:]*, DNS 2001:db8:1::53"
fi
log=$(mktemp)
# A session of its own, so that QEMU stops with the rest when the checks are done.
BASE_KERNEL_CPUS=4 BASE_KERNEL_TAP="$tap" BASE_KERNEL_PARAMETERS="$parameters" \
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
# Wait for both addresses: an advertisement may come before the guest listens, so it is sent until they are taken; and the link-local address may be taken after the other.
for _ in $(seq 1 30); do
	[ "$mode" = fixed ] || python3 -I bench/advertise.py "$tap" 2001:db8:1::
	grep -q "$expected" "$log" && break
	sleep 1
done
grep -q "$expected" "$log" || { echo "not configured as expected: $expected"; cat "$log"; exit 1; }
ping -6 -c 3 -i 0.2 -W 2 "$link_local%$tap"
ping -6 -c 3 -i 0.2 -W 2 "$global"
python3 -I bench/udp_echo.py "$global" 200
python3 -I bench/udp_echo.py "$link_local%$tap" 50
python3 -I bench/tcp_echo.py "$global"
if [ "$mode" = fixed ]; then
	# With IPv4 off, the guest has no IPv4 address to answer at.
	if ping -c 2 -i 0.2 -W 1 10.80.0.2 >/dev/null 2>&1; then
		echo "IPv4 answered, though off"
		exit 1
	fi
	echo "IPv4 off: unanswered"
else
	python3 -I bench/udp_echo.py 10.80.0.2 50
fi
grep "network" "$log"
