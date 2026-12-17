#!/usr/bin/env bash
# Autoconfigure IPv6 against Linux, without privileges: unshare -rn bench/ipv6.sh [--release]
#
# Inside a user and network namespace, boot the `network` example on a tap device of its own, on four CPUs, so that neighbor discovery crosses shards; advertise a prefix to it as a router would (bench/advertise.py); then wait for it to take an address in the prefix, ping it there and at its link-local address, and echo UDP and TCP through its dual-stack sockets over IPv6, and over IPv4.
set -euo pipefail
cd "$(dirname "$0")/.."
profile="${1:-}"
tap=bkipv6
ip link set lo up
ip tuntap add dev "$tap" mode tap multi_queue
# This end's link-local address is usable at once, so that the advertisement can go as soon as the guest is up.
sysctl -qw "net.ipv6.conf.$tap.accept_dad=0"
ip addr add 10.80.0.1/24 dev "$tap"
ip addr add 2001:db8:1::1/64 dev "$tap"
ip link set "$tap" up
log=$(mktemp)
# A session of its own, so that QEMU stops with the rest when the checks are done.
BASE_KERNEL_CPUS=4 BASE_KERNEL_TAP="$tap" BASE_KERNEL_PARAMETERS="ip=10.80.0.2/24" \
	setsid cargo boot -q $profile --example network -- 300 >"$log" 2>&1 &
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
# The guest's addresses come from QEMU's default link address, 52:54:00:12:34:56.
link_local=fe80::5054:ff:fe12:3456
global=2001:db8:1:0:5054:ff:fe12:3456
# Advertise until the guest has both addresses: the first advertisement may come before it listens, and the link-local address may be taken after the other.
expected="IPv6 $link_local, $global via fe80::[0-9a-f:]*, DNS 2001:db8:1::53"
for _ in $(seq 1 30); do
	python3 -I bench/advertise.py "$tap" 2001:db8:1::
	grep -q "$expected" "$log" && break
	sleep 1
done
grep -q "$expected" "$log" || { echo "no addresses from the advertisement"; cat "$log"; exit 1; }
ping -6 -c 3 -i 0.2 -W 2 "$link_local%$tap"
ping -6 -c 3 -i 0.2 -W 2 "$global"
python3 -I bench/udp_echo.py "$global" 200
python3 -I bench/udp_echo.py "$link_local%$tap" 50
python3 -I bench/tcp_echo.py "$global"
python3 -I bench/udp_echo.py 10.80.0.2 50
grep "IPv6" "$log"
