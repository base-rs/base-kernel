#!/usr/bin/env bash
# Boot as Google Compute Engine would, locally, without privileges: unshare -rn bench/gce.sh [--release]
#
# Inside a user and network namespace, make a tap device as a GCP network presents one: an MTU of 1460, which the network enforces, dropping what the guest sends beyond it, while this end, keeping to it itself, offers TCP segments of a 1500-byte MTU, as a peer beyond the network would, the guest's address alone on its network, a /32, and the router beyond it, 10.128.0.1, here this end's address; and a DHCP server that grants them as GCE's does (bench/dhcp_server.py), naming the metadata server, 169.254.169.254, as the DNS server and itself. For IPv6, as a dual-stack subnet has it: router advertisements that say addresses come from DHCPv6, with the MTU and no prefix (bench/advertise.py managed), every half second from before the guest boots, so that one comes while its link-local address is tentative, as GCE's router answers its first solicitation; a DHCPv6 server that leases the guest an address, a /128, naming the metadata server's IPv6 address, fd20:ce::254, as the DNS server, for 40 seconds, preferred for 20, so that it is renewed every 10, the first Renew failing with UnspecFail, which the guest must survive (bench/dhcpv6_server.py); and a peer beyond the router, 2001:db8:ffff::1, here this end too. Once the guest is configured, check that it idles, rather than spinning, as it would on a timer it never meets. Boot the `network` example, built for GCP alone (`platform-gce`, unless BASE_KERNEL_FEATURES gives cargo other arguments), through UEFI from a disk image, as GCP boots one, its disk on virtio-scsi, without QEMU's debug exit device, on a machine without PCI's memory-mapped configuration space (i440FX), as GCP's are, so that PCI is found through the legacy ports, on a CPU without the TSC-deadline timer, as E2's are, with a legacy virtio-net device (virtio 0.9.5), without the modern interface or ANY_LAYOUT, as GCP's is, and check that it took both leases as given, the MTU included; then, over each family, ping it with packets of the full MTU that must not fragment, and echo UDP and 64 MiB of TCP, whose full segments a stack sending more than the MTU would lose.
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
# The image for GCP alone, unless BASE_KERNEL_FEATURES says otherwise (cargo's arguments), so that this shows the profile has what GCP needs.
# Set but empty, it builds the default image, for every platform.
features="${BASE_KERNEL_FEATURES---no-default-features --features platform-gce}"
guest=10.128.0.2
router=10.128.0.1
guest6=2001:db8:7a1::2
peer6=2001:db8:ffff::1
dns6=fd20:ce::254
ip link set lo up
ip tuntap add dev "$tap" mode tap multi_queue
# This end's link-local address, the router's, is usable at once, so that its advertisements can go as soon as the guest is up.
sysctl -qw "net.ipv6.conf.$tap.accept_dad=0"
ip addr add "$router/32" dev "$tap"
ip addr add 169.254.169.254/32 dev "$tap"
ip addr add "$peer6/128" dev "$tap"
ip addr add "$dns6/128" dev "$tap"
ip link set "$tap" mtu 1460 up
# Segments of 1460 bytes offered, as from a 1500-byte MTU, so that only the guest's own limit keeps what it sends within the network's.
ip route add "$guest/32" dev "$tap" advmss 1460
ip -6 route add "$guest6/128" dev "$tap" advmss 1440
# GCP's network: packets beyond its MTU, 1460 bytes, from the guest, dropped; IPv6's length counts only what follows its 40-byte header.
tc qdisc add dev "$tap" clsact
tc filter add dev "$tap" ingress protocol ip basic match "cmp(u16 at 2 layer network gt 1460)" action drop
tc filter add dev "$tap" ingress protocol ipv6 basic match "cmp(u16 at 4 layer network gt 1420)" action drop
log=$(mktemp)
dhcp=$(mktemp)
dhcp6=$(mktemp)
python3 -I bench/dhcp_server.py "$tap" "$guest" "$router" >"$dhcp" 2>&1 &
server=$!
python3 -I bench/dhcpv6_server.py "$tap" "$guest6" "$dns6" 20 40 --unreliable >"$dhcp6" 2>&1 &
server6=$!
for _ in $(seq 1 50); do
	grep -q listening "$dhcp" && grep -q listening "$dhcp6" && break
	sleep 0.1
done
# The router's advertisements, which may come before the guest listens, or while its link-local address is tentative.
while true; do
	python3 -I bench/advertise.py "$tap" managed 2>/dev/null || true
	sleep 0.5
done &
advertiser=$!
# A session of its own, so that QEMU stops with the rest when the checks are done.
# Without segmentation offload, so that every frame through the tap is a packet of its own, of the size the filter judges, as GCP's network judges each segment.
# And without ANY_LAYOUT, as GCP's device, so that each frame's header goes in a descriptor of its own.
offloads=host_tso4=off,host_tso6=off,guest_tso4=off,guest_tso6=off,host_ufo=off,guest_ufo=off,any_layout=off
BASE_KERNEL_BOOT=uefi BASE_KERNEL_DEBUG_EXIT=0 BASE_KERNEL_MACHINE=pc BASE_KERNEL_CPU_FEATURES=-tsc-deadline BASE_KERNEL_VIRTIO=legacy BASE_KERNEL_CPUS=2 BASE_KERNEL_TAP="$tap" BASE_KERNEL_NET_OPTIONS="$offloads" \
	setsid cargo boot -q $profile $features --example network -- 300 >"$log" 2>&1 &
vm=$!
stop() {
	kill -TERM -- -"$vm" 2>/dev/null || true
	kill "$server" "$server6" "$advertiser" 2>/dev/null || true
	while kill -0 -- -"$vm" 2>/dev/null; do
		sleep 0.1
	done
	rm -f "$log" "$dhcp" "$dhcp6"
}
trap stop EXIT
for _ in $(seq 1 1200); do
	grep -q "answering" "$log" && break
	sleep 0.1
done
grep -q "answering" "$log" || { cat "$log" "$dhcp"; exit 1; }
expected="network $guest/32 via $router, DNS 169.254.169.254, MTU 1460, leased from 169.254.169.254"
grep -q "$expected" "$log" || { echo "not leased as expected: $expected"; cat "$log" "$dhcp"; exit 1; }
expected6="network IPv6 fe80::5054:ff:fe12:3456, $guest6 via fe80::[0-9a-f:]*, DNS $dns6"
for _ in $(seq 1 300); do
	grep -q "$expected6" "$log" && break
	sleep 0.1
done
grep -q "$expected6" "$log" || { echo "not leased as expected: $expected6"; cat "$log" "$dhcp6"; exit 1; }
# Idle, the guest's CPUs halt: QEMU uses little of one CPU's time over two seconds, as it is checked here and once the lease has been renewed.
qemu=$(pgrep -g "$vm" -f qemu-system | head -1)
idles() {
	local before used hz
	before=$(awk '{print $14 + $15}' "/proc/$qemu/stat")
	sleep 2
	used=$(($(awk '{print $14 + $15}' "/proc/$qemu/stat") - before))
	hz=$(getconf CLK_TCK)
	((used * 4 < 2 * hz)) || { echo "the guest is busy while idle, $1: $used of $((2 * hz)) ticks in 2 s"; cat "$log"; exit 1; }
}
idles "once leased"
# The first Renew fails; the guest keeps its address and rebinds it, at T2, 16 seconds after the lease.
for _ in $(seq 1 300); do
	grep -q rebind "$dhcp6" && break
	sleep 0.1
done
grep -q unspecfail "$dhcp6" && grep -q rebind "$dhcp6" || { echo "not rebound after a failed renewal"; cat "$log" "$dhcp6"; exit 1; }
ping -c 3 -i 0.2 -W 2 "$guest"
# Packets of the full MTU, 1460 bytes, which may not be fragmented. A reply is as large as its request, so this shows that the network carries the MTU, not that the guest keeps to it: TCP's echo below, whose segments the guest sizes itself, shows that.
ping -c 3 -i 0.2 -W 2 -M do -s 1432 "$guest"
# Datagrams up to the MTU too, which Linux would otherwise fragment, as the kernel does not reassemble.
python3 -I bench/udp_echo.py "$guest" 200 7 1460
python3 -I bench/tcp_echo.py "$guest"
ping -6 -c 3 -i 0.2 -W 2 "$guest6"
ping -6 -c 3 -i 0.2 -W 2 -M do -s 1412 "$guest6"
python3 -I bench/udp_echo.py "$guest6" 200 7 1460
python3 -I bench/tcp_echo.py "$guest6"
# Renewed since, ten seconds after rebinding, and never given up.
renewed() { awk '/^rebind/ { rebound = 1; next } rebound && /^renew/ { found = 1 } END { exit !found }' "$dhcp6"; }
for _ in $(seq 1 200); do
	renewed && break
	sleep 0.1
done
renewed || { echo "not renewed after rebinding"; cat "$dhcp6"; exit 1; }
idles "once renewed"
# Every configuration printed after the address was leased still has it; a notice that an address was another's is not one.
if grep "network IPv6" "$log" | grep -v "given up" | awk -v address="$guest6" 'index($0, address) { leased = 1; next } leased { lost = 1 } END { exit !lost }'; then
	echo "the leased address was given up"
	grep "network IPv6" "$log"
	exit 1
fi
echo "gce: $(grep -o "network $guest[^,]*, DNS [^,]*, MTU [0-9]*" "$log"); $(grep -o "network IPv6 .*" "$log" | tail -1)"
