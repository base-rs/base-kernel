#!/usr/bin/env bash
# Look names up by DNS against a server on Linux, without privileges: unshare -rn bench/dns.sh [--release] [advertised|ipv6-only]
#
# Inside a user and network namespace, run a DNS server for a small zone (bench/dns_server.py) on a tap device, and boot the `resolve` example on it, which looks up names through `(Literals, Dns)`. By default, the image is given both families' addresses and the servers by hand (`dns=10.81.0.9,10.81.0.1`); with `advertised`, IPv4 is off and the server that answers is the one a router advertises (bench/advertise.py, `2001:db8:2::53`); with `ipv6-only`, the image is built without IPv4 and given the servers' IPv6 addresses. In each, the first server is an address on the link that no host has, so that every lookup waits out its timeout before asking the next. Then check what each name resolved to: both families, IPv6's first, since the image has a global IPv6 address, or IPv6's alone without IPv4; through an alias; a name with IPv4's address alone; a name that does not exist; that the name looked up twice was asked of the server once; and that a lookup cancelled while it waits on the silent server ends as cancelled. BASE_KERNEL_FEATURES adds cargo's arguments for the image, such as a platform's features.
set -euo pipefail
cd "$(dirname "$0")/.."
profile=""
mode=given
# Cargo's arguments for the image: BASE_KERNEL_FEATURES's, such as a platform's features; for ipv6-only, every platform's capabilities without IPv4, unless BASE_KERNEL_FEATURES gives others, which must leave IPv4 out too, as a platform's profile, which has IPv4, cannot.
features="${BASE_KERNEL_FEATURES:-}"
for argument in "$@"; do
	case "$argument" in
	--release) profile=--release ;;
	advertised) mode=advertised ;;
	ipv6-only) mode=ipv6-only features="${BASE_KERNEL_FEATURES:---no-default-features --features all-platforms}" ;;
	*) echo "usage: bench/dns.sh [--release] [advertised|ipv6-only]" >&2; exit 2 ;;
	esac
done
tap=bkdns
ip link set lo up
# Firecracker's device has one queue pair, and opens a tap device of one queue.
queues=multi_queue
[ "${BASE_KERNEL_VMM:-}" != firecracker ] || queues=""
ip tuntap add dev "$tap" mode tap $queues
# This end's addresses are usable at once, so that the server answers as soon as the guest asks.
sysctl -qw "net.ipv6.conf.$tap.accept_dad=0"
ip addr add 10.81.0.1/24 dev "$tap"
ip addr add 2001:db8:2::1/64 dev "$tap"
ip addr add 2001:db8:2::53/64 dev "$tap"
ip link set "$tap" up
case "$mode" in
given) parameters="ip=10.81.0.2/24 ipv6=2001:db8:2::5/64 gateway6=2001:db8:2::1 dns=10.81.0.9,10.81.0.1" ;;
advertised) parameters="ip=off dns=2001:db8:2::9" ;;
ipv6-only) parameters="ipv6=2001:db8:2::5/64 gateway6=2001:db8:2::1 dns=2001:db8:2::9,2001:db8:2::1" ;;
esac
log=$(mktemp)
queries=$(mktemp)
python3 -I bench/dns_server.py 10.81.0.1 2001:db8:2::1 >"$queries" 2>&1 &
server=$!
# A session of its own, so that QEMU stops with the rest when the checks are done.
BASE_KERNEL_CPUS=2 BASE_KERNEL_TAP="$tap" BASE_KERNEL_PARAMETERS="$parameters" \
	setsid cargo boot -q $profile $features --example resolve -- \
	service.test alias.test v4only.test missing.test service.test '~cancelled.test' >"$log" 2>&1 &
vm=$!
stop() {
	kill -TERM -- -"$vm" 2>/dev/null || true
	kill "$server" 2>/dev/null || true
	while kill -0 -- -"$vm" 2>/dev/null; do
		sleep 0.1
	done
	rm -f "$log" "$queries"
}
trap stop EXIT
# Until it has looked every name up; advertising, until then, since an advertisement may come before the guest listens.
for _ in $(seq 1 600); do
	grep -q "resolve: done" "$log" && break
	[ "$mode" != advertised ] || python3 -I bench/advertise.py "$tap" 2001:db8:2:: 2>/dev/null || true
	sleep 0.5
done
grep -q "resolve: done" "$log" || { echo "not done"; cat "$log" "$queries"; exit 1; }
if [ "$mode" = ipv6-only ]; then
	both="2001:db8:2::1"
	ipv4_alone="NameNotFound"
else
	both="2001:db8:2::1 10.81.0.1"
	ipv4_alone="10.81.0.1"
fi
expected="resolve: service.test: $both
resolve: alias.test: $both
resolve: v4only.test: $ipv4_alone
resolve: missing.test: NameNotFound
resolve: service.test: $both
resolve: cancelled.test: cancelled"
found=$(grep "^resolve: .*: " "$log")
[ "$found" = "$expected" ] || { echo "resolved otherwise than expected:"; diff <(echo "$expected") <(echo "$found") || true; cat "$log" "$queries"; exit 1; }
# The silent server delays every lookup, and the cancelled one ends before the server that answers is asked.
! grep -q "cancelled.test" "$queries" || { echo "the cancelled lookup was answered:"; cat "$queries"; exit 1; }
# Asked once for each name and kind, the second lookup answered from the cache; never for IPv4's addresses without IPv4.
service=$(grep -c "^query service.test" "$queries")
if [ "$mode" = ipv6-only ]; then
	[ "$service" = 1 ] && ! grep -q " A$" "$queries" || { echo "asked otherwise than expected:"; cat "$queries"; exit 1; }
else
	[ "$service" = 2 ] || { echo "asked otherwise than expected:"; cat "$queries"; exit 1; }
fi
echo "dns $mode: $(grep -c "^query" "$queries") queries; $(grep "^resolve: service.test" "$log" | head -1 | cut -d' ' -f2-)"
