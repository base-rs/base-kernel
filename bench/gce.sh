#!/usr/bin/env bash
# Boot as Google Compute Engine would, locally, without privileges: unshare -rn bench/gce.sh [--release]
#
# Inside a user and network namespace, make a tap device as a GCP network presents one: an MTU of 1460, which the network enforces, dropping what the guest sends beyond it, while this end, keeping to it itself, offers TCP segments of a 1500-byte MTU, as a peer beyond the network would, the guest's address alone on its network, a /32, and the router beyond it, 10.128.0.1, here this end's address; and a DHCP server that grants them as GCE's does (bench/dhcp_server.py), naming the metadata server, 169.254.169.254, as the DNS server and itself. Boot the `network` example through UEFI from a disk image, as GCP boots one, its disk on virtio-scsi, without QEMU's debug exit device, and check that it took the lease as given, the MTU included; then ping it with packets of the full MTU that must not fragment, and echo UDP and 64 MiB of TCP, whose full segments a stack sending more than the MTU would lose.
set -euo pipefail
cd "$(dirname "$0")/.."
profile=""
for argument in "$@"; do
	case "$argument" in
	--release) profile=--release ;;
	*) echo "usage: bench/gce.sh [--release]" >&2; exit 2 ;;
	esac
done
tap=bkgce
guest=10.128.0.2
router=10.128.0.1
ip link set lo up
ip tuntap add dev "$tap" mode tap multi_queue
ip addr add "$router/32" dev "$tap"
ip addr add 169.254.169.254/32 dev "$tap"
ip link set "$tap" mtu 1460 up
# Segments of 1460 bytes offered, as from a 1500-byte MTU, so that only the guest's own limit keeps what it sends within the network's.
ip route add "$guest/32" dev "$tap" advmss 1460
# GCP's network: IPv4 packets beyond its MTU, 1460 bytes, from the guest, dropped.
tc qdisc add dev "$tap" clsact
tc filter add dev "$tap" ingress protocol ip basic match "cmp(u16 at 2 layer network gt 1460)" action drop
log=$(mktemp)
dhcp=$(mktemp)
python3 -I bench/dhcp_server.py "$tap" "$guest" "$router" >"$dhcp" 2>&1 &
server=$!
for _ in $(seq 1 50); do
	grep -q listening "$dhcp" && break
	sleep 0.1
done
# A session of its own, so that QEMU stops with the rest when the checks are done.
# Without segmentation offload, so that every frame through the tap is a packet of its own, of the size the filter judges, as GCP's network judges each segment.
offloads=host_tso4=off,host_tso6=off,guest_tso4=off,guest_tso6=off,host_ufo=off,guest_ufo=off
BASE_KERNEL_BOOT=uefi BASE_KERNEL_DEBUG_EXIT=0 BASE_KERNEL_CPUS=2 BASE_KERNEL_TAP="$tap" BASE_KERNEL_NET_OPTIONS="$offloads" \
	setsid cargo boot -q $profile --example network -- 300 >"$log" 2>&1 &
vm=$!
stop() {
	kill -TERM -- -"$vm" 2>/dev/null || true
	kill "$server" 2>/dev/null || true
	while kill -0 -- -"$vm" 2>/dev/null; do
		sleep 0.1
	done
	rm -f "$log" "$dhcp"
}
trap stop EXIT
for _ in $(seq 1 1200); do
	grep -q "answering" "$log" && break
	sleep 0.1
done
grep -q "answering" "$log" || { cat "$log" "$dhcp"; exit 1; }
expected="network $guest/32 via $router, DNS 169.254.169.254, MTU 1460, leased from 169.254.169.254"
grep -q "$expected" "$log" || { echo "not leased as expected: $expected"; cat "$log" "$dhcp"; exit 1; }
ping -c 3 -i 0.2 -W 2 "$guest"
# Packets of the full MTU, 1460 bytes, which may not be fragmented. A reply is as large as its request, so this shows that the network carries the MTU, not that the guest keeps to it: TCP's echo below, whose segments the guest sizes itself, shows that.
ping -c 3 -i 0.2 -W 2 -M do -s 1432 "$guest"
# Datagrams up to the MTU too, which Linux would otherwise fragment, as the kernel does not reassemble.
python3 -I bench/udp_echo.py "$guest" 200 7 1460
python3 -I bench/tcp_echo.py "$guest"
echo "gce: $(grep -o "network $guest[^,]*, DNS [^,]*, MTU [0-9]*" "$log")"
