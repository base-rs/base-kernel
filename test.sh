#!/usr/bin/env bash
# Run the protocol tests on the host, boot our kernel's examples in QEMU and check their exit statuses, check the heap cache's kernel parameter, reclaim and statistics, profile one under load, lease an address by DHCP on QEMU's user-mode network, stop examples with the power button and Ctrl-C, echo TCP through a lossy path to Linux in a user namespace, autoconfigure IPv6 from a router advertisement there, and by hand, with and without IPv4 built in, and, given the tap device, ping the network example and send UDP bursts from it; and boot the examples and conformance suites built for aarch64 (`aarch64_check`), which `--aarch64` runs alone: test.sh [--release] [--aarch64]
# Requires rustup's `cargo` on the PATH.
set -uo pipefail
cd "$(dirname "$0")"
failures=0

# expect STATUS CPUS PACKAGE EXAMPLE [ARGUMENTS...]
expect() {
	local status="$1" cpus="$2" package="$3" example="$4"
	shift 4
	local output
	output=$(BASE_KERNEL_CPUS="$cpus" BASE_KERNEL_PARAMETERS="env=GREETING=hello" timeout 120 cargo boot -q ${PROFILE:-} -p "$package" --example "$example" -- "$@" 2>&1)
	local actual=$?
	if [ "$actual" -eq "$status" ]; then
		echo "ok   $example on $cpus CPUs${BASE_KERNEL_CPU_FEATURES:+ ($BASE_KERNEL_CPU_FEATURES)}: status $actual"
	else
		echo "FAIL $example on $cpus CPUs${BASE_KERNEL_CPU_FEATURES:+ ($BASE_KERNEL_CPU_FEATURES)}: status $actual, expected $status"
		echo "$output" | tail -20 | sed 's/^/     /'
		failures=$((failures + 1))
	fi
}

# network_check CPUS: boot the `network` example on the tap device, ping it, and echo UDP datagrams and TCP connections through it: every echo request, datagram and byte must come back intact, and fragments be ignored.
network_check() {
	local cpus="$1" log
	log=$(mktemp)
	BASE_KERNEL_CPUS="$cpus" BASE_KERNEL_TAP="$TAP" BASE_KERNEL_PARAMETERS="ip=$ADDRESS/24" \
		timeout 120 cargo boot -q ${PROFILE:-} --example network -- 15 >"$log" 2>&1 &
	local vm=$!
	for _ in $(seq 1 600); do
		grep -q "answering" "$log" && break
		sleep 0.1
	done
	local problems=()
	ping -q -c 500 -i 0.002 -W 1 "$ADDRESS" | grep -q " 0% packet loss" || problems+=("small pings lost")
	ping -q -c 200 -i 0.002 -W 1 -s 1472 "$ADDRESS" | grep -q " 0% packet loss" || problems+=("full-size pings lost")
	python3 -I bench/udp_echo.py "$ADDRESS" 1000 >/dev/null || problems+=("UDP datagrams lost or corrupted")
	local tcp
	tcp=$(timeout 60 python3 -I bench/tcp_echo.py "$ADDRESS") || problems+=("TCP echo failed: $(tail -1 <<<"$tcp")")
	# `ping` fails when nothing answers, so check its summary rather than its status.
	local fragmented
	fragmented=$(ping -q -c 2 -W 1 -s 3000 "$ADDRESS" || true)
	grep -q "100% packet loss" <<<"$fragmented" || problems+=("a fragmented ping was answered")
	wait "$vm"
	local status=$?
	[ "$status" -eq 0 ] || problems+=("status $status")
	if [ ${#problems[@]} -eq 0 ]; then
		echo "ok   network on $cpus CPUs: $(grep -o '[0-9]* frames received.*' "$log")"
	else
		echo "FAIL network on $cpus CPUs: ${problems[*]}"
		tail -20 "$log" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
	rm -f "$log"
}

# features_of VARIABLE=VALUE...: the value of BASE_KERNEL_FEATURES among the assignments, cargo's arguments for the image, such as a platform's features.
features_of() {
	local assignment
	for assignment in "$@"; do
		case "$assignment" in
		BASE_KERNEL_FEATURES=*) printf '%s\n' "${assignment#*=}" ;;
		esac
	done
}

# mismatch_check: images built for one platform, booted on another's machine, say what they lack: QEMU's, without the TSC-deadline timer, as on GCP's E2 machines, stops at once; and on i440FX, without an MCFG, finds no PCI devices, and so no network, but runs its program. And an image without a network driver names the device it has no driver for, with the feature that builds one, and runs on loopback.
mismatch_check() {
	local output features="--no-default-features --features platform-qemu"
	# A core's threads listed together, as QEMU lists them, numbered every core's first before any second.
	output=$(BASE_KERNEL_CPUS=4,threads=2 timeout 120 cargo boot -q ${PROFILE:-} -p base-kernel-system --example hello 2>&1 </dev/null)
	if grep -q "4 CPUs, x2APIC IDs \[0, 2, 1, 3\]; 2 threads a core, cores \[0, 1, 0, 1\]" <<<"$output"; then
		echo "ok   CPUs of two threads a core: numbered a core's first threads first"
	else
		echo "FAIL CPUs of two threads a core: not numbered a core's first threads first"
		grep -a "CPUs" <<<"$output" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
	output=$(BASE_KERNEL_CPU_FEATURES=-tsc-deadline BASE_KERNEL_CPUS=2 timeout 120 cargo boot -q ${PROFILE:-} $features -p base-kernel-system --example hello 2>&1 </dev/null)
	if grep -q "the CPU lacks the TSC-deadline timer, and this image was built without \`timer-apic-oneshot\`" <<<"$output"; then
		echo "ok   platform-qemu without the TSC-deadline timer: says it lacks timer-apic-oneshot"
	else
		echo "FAIL platform-qemu without the TSC-deadline timer: no message saying what it lacks"
		tail -10 <<<"$output" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
	output=$(BASE_KERNEL_MACHINE=pc BASE_KERNEL_USER_NETWORK= BASE_KERNEL_CPUS=2 timeout 120 cargo boot -q ${PROFILE:-} $features --example network -- 1 2>&1 </dev/null)
	local status=$?
	if [ "$status" -eq 0 ] && grep -q "no PCI devices: without an MCFG, and without \`pci-ports\`" <<<"$output"; then
		echo "ok   platform-qemu without an MCFG: says it lacks pci-ports, and runs without a network: status $status"
	else
		echo "FAIL platform-qemu without an MCFG: status $status, or no message saying what it lacks"
		tail -10 <<<"$output" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
	output=$(BASE_KERNEL_USER_NETWORK= BASE_KERNEL_CPUS=2 timeout 120 cargo boot -q ${PROFILE:-} --no-default-features --features ipv4,timer-tsc-deadline,pci-ecam --example network -- 1 2>&1 </dev/null)
	status=$?
	if [ "$status" -eq 0 ] && grep -q "a virtio-net device, .*, which this image was built without: its driver is the feature \`virtio-net\`" <<<"$output"; then
		echo "ok   an image without virtio-net: names the device and its feature, and runs on loopback: status $status"
	else
		echo "FAIL an image without virtio-net: status $status, or no message naming the device and its feature"
		tail -10 <<<"$output" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
}

# dhcp_check [NAME LINES VARIABLE=VALUE...]: boot the `network` example, built for CHECK_TARGET (x86_64-unknown-hermit by default), on QEMU's user-mode network without an address, which it must lease from QEMU's DHCP server before the program starts, with its router and DNS server, and echo a megabyte over TCP through a forwarded port, shard 0's queue pair having interrupted; with NAME, on the machine the variables make for `run.sh`, its log having each of LINES, patterns separated by `|`, so that the check shows the machine is as asked.
dhcp_check() {
	local name="${1:+ ($1)}" lines="${2:-}"
	shift $(($# > 1 ? 2 : $#))
	local log port features
	features=$(features_of "$@")
	log=$(mktemp)
	port=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
	env "$@" BASE_KERNEL_CPUS=2 BASE_KERNEL_USER_NETWORK="hostfwd=tcp:127.0.0.1:$port-:7" \
		timeout 120 cargo run -q --target "${CHECK_TARGET:-x86_64-unknown-hermit}" ${PROFILE:-} $features --example network -- 10 >"$log" 2>&1 &
	local vm=$!
	for _ in $(seq 1 600); do
		grep -q "answering" "$log" && break
		sleep 0.1
	done
	local problems=()
	grep -q "^base-kernel: network 10.0.2.15/24 via 10.0.2.2, DNS 10.0.2.3, leased from 10.0.2.2" "$log" || problems+=("no lease")
	# The lease comes before the program starts.
	[ "$(grep -n -m1 "leased from" "$log" | cut -d: -f1)" -lt "$(grep -n -m1 "answering" "$log" | cut -d: -f1)" ] 2>/dev/null || problems+=("leased late")
	# User-mode networking is slow: a megabyte shows the address carries TCP.
	timeout 30 python3 -I -c '
import os, socket, sys
data = os.urandom(1 << 20)
with socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=20) as connection:
    connection.sendall(data)
    connection.shutdown(socket.SHUT_WR)
    echoed = bytearray()
    while chunk := connection.recv(65536):
        echoed += chunk
sys.exit(echoed != data)
' "$port" || problems+=("TCP echo through the forwarded port failed")
	wait "$vm"
	local status=$?
	[ "$status" -eq 0 ] || problems+=("status $status")
	# Shard 0's queue pair interrupted at least once, as the example's report says at its end, which a device whose interrupts never arrive, served by polling alone, does not.
	grep -q "shards whose queue pairs have interrupted: 0" "$log" || problems+=("shard 0's queue pair never interrupted")
	local line
	while IFS= read -r line; do
		[ -z "$line" ] || grep -q "$line" "$log" || problems+=("no \"$line\"")
	done <<<"${lines//|/$'\n'}"
	if [ ${#problems[@]} -eq 0 ]; then
		echo "ok   network by DHCP$name: $(grep -o '10.0.2.15/24.*' "$log")"
	else
		echo "FAIL network by DHCP$name: ${problems[*]}"
		tail -20 "$log" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
	rm -f "$log"
}

# boot_stopping EXAMPLE LOG INPUT [ARGUMENTS...]: boot EXAMPLE, built for CHECK_TARGET (x86_64-unknown-hermit by default), in the background with its output in LOG, emptied first, its serial input from the FIFO INPUT, and its monitor on the socket MONITOR names, for at most BOOT_SECONDS (60 by default), and wait until it is running; sets `vm`.
boot_stopping() {
	local example="$1" log="$2" input="$3"
	shift 3
	: >"$log"
	BASE_KERNEL_CPUS=2 BASE_KERNEL_MONITOR="$MONITOR" \
		timeout "${BOOT_SECONDS:-60}" cargo run -q --target "${CHECK_TARGET:-x86_64-unknown-hermit}" ${PROFILE:-} --example "$example" -- "$@" <"$input" >"$log" 2>&1 &
	vm=$!
	for _ in $(seq 1 $((${BOOT_SECONDS:-60} * 10))); do
		grep -q "waiting for a signal\|answering" "$log" && break
		sleep 0.1
	done
}

# press_power_button: send `system_powerdown` through the monitor on the socket MONITOR names.
press_power_button() {
	python3 -I -c '
import socket, sys
with socket.socket(socket.AF_UNIX) as monitor:
    monitor.connect(sys.argv[1])
    monitor.sendall(b"system_powerdown\n")
    monitor.recv(4096)
' "$MONITOR"
}

# stop_check: the power button raises SIGTERM and Ctrl-C on the console SIGINT, which `stop` handles, exiting with their numbers; `network`, which handles neither, stops with status 0 when the button is pressed; and a program's exit powers the machine off without the debug exit device.
stop_check() {
	local log input problems=() status
	log=$(mktemp)
	input=$(mktemp -u)
	# A short path: a socket's is limited to 108 bytes.
	MONITOR=$(mktemp -u /tmp/bk-monitor.XXXXXX)
	mkfifo "$input"
	# Held open, so that the machine's serial input does not end.
	exec 3<>"$input"
	boot_stopping stop "$log" "$input"
	press_power_button
	wait "$vm"
	status=$?
	[ "$status" -eq 15 ] || problems+=("the power button: status $status, expected 15")
	boot_stopping stop "$log" "$input"
	printf '\x03' >&3
	wait "$vm"
	status=$?
	[ "$status" -eq 2 ] || problems+=("Ctrl-C: status $status, expected 2")
	boot_stopping network "$log" "$input" 30
	press_power_button
	wait "$vm"
	status=$?
	{ [ "$status" -eq 0 ] && grep -q "signal 15, which the program does not handle" "$log"; } ||
		problems+=("an unhandled power button: status $status, expected 0")
	BASE_KERNEL_DEBUG_EXIT=0 timeout 60 cargo boot -q ${PROFILE:-} -p base-kernel-system --example hello >"$log" 2>&1 </dev/null
	status=$?
	# By soft-off, not the reset that follows it if soft-off fails, after which QEMU, with `-no-reboot`, exits 0 too.
	{ [ "$status" -eq 0 ] && ! grep -q "soft-off did not stop the machine" "$log"; } ||
		problems+=("powering off at exit: QEMU's status $status, expected 0, by soft-off")
	exec 3>&-
	if [ ${#problems[@]} -eq 0 ]; then
		echo "ok   stopping: the power button and Ctrl-C, handled and not, and powering off at exit"
	else
		echo "FAIL stopping: ${problems[*]}"
		tail -20 "$log" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
	rm -f "$log" "$MONITOR" "$input"
}

# interrupt_check NAME [VARIABLE=VALUE...]: Ctrl-C on the serial console raises SIGINT, which `stop` handles, exiting with its number: `stop` built for CHECK_TARGET, before it boots, so that the wait is the boot's, and booted on the machine the variables make for `run.sh`, given 120 s, as an emulated machine's firmware may take a while on a busy host, as `dhcp_check` is.
interrupt_check() {
	local name="$1" assignment log input status BOOT_SECONDS=120
	shift
	for assignment in "$@"; do
		local -x "$assignment"
	done
	cargo build -q --target "${CHECK_TARGET:-x86_64-unknown-hermit}" ${PROFILE:-} --example stop
	log=$(mktemp)
	input=$(mktemp -u)
	MONITOR=$(mktemp -u /tmp/bk-monitor.XXXXXX)
	mkfifo "$input"
	# Held open, so that the machine's serial input does not end.
	exec 4<>"$input"
	boot_stopping stop "$log" "$input"
	printf '\x03' >&4
	wait "$vm"
	status=$?
	exec 4>&-
	if [ "$status" -eq 2 ]; then
		echo "ok   Ctrl-C ($name): SIGINT, status 2"
	else
		echo "FAIL Ctrl-C ($name): status $status, expected 2"
		tail -20 "$log" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
	rm -f "$log" "$MONITOR" "$input"
}

# send_check CPUS: boot the `udp_send` example on the tap device, sending a burst larger than the transmit queue from a thread that never polls the device, and a datagram to an absent host: every datagram must arrive, and the stack must give up on the absent host.
send_check() {
	local cpus="$1" log received count=2000
	log=$(mktemp)
	received=$(mktemp)
	python3 -I bench/udp_receive.py "${HOST_ADDRESS}" 9100 >"$received" 2>&1 &
	local listener=$!
	for _ in $(seq 1 100); do
		grep -q "listening" "$received" && break
		sleep 0.1
	done
	BASE_KERNEL_CPUS="$cpus" BASE_KERNEL_TAP="$TAP" BASE_KERNEL_PARAMETERS="ip=$ADDRESS/24" \
		timeout 120 cargo boot -q ${PROFILE:-} --example udp_send -- "${HOST_ADDRESS}:9100" "$count" "$ABSENT_ADDRESS" >"$log" 2>&1
	local status=$?
	wait "$listener"
	local problems=()
	[ "$status" -eq 0 ] || problems+=("status $status")
	grep -q "^$count distinct datagrams received" "$received" || problems+=("datagrams lost: $(tail -1 "$received")")
	if [ ${#problems[@]} -eq 0 ]; then
		echo "ok   udp_send on $cpus CPUs: $(grep -o '[0-9]* datagrams sent.*' "$log")"
	else
		echo "FAIL udp_send on $cpus CPUs: ${problems[*]}"
		tail -20 "$log" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
	rm -f "$log" "$received"
}

# lossy_check: echo TCP through a path to Linux that delays and loses frames, on a tap device in a user and network namespace (bench/lossy.sh), where the host allows what that needs: every byte must come back.
lossy_check() {
	local probe='ip tuntap add dev probe mode tap multi_queue && tc qdisc add dev probe root netem loss 1% && tc qdisc add dev probe ingress && tc filter add dev probe ingress matchall action gact pass random netrand drop 100 && [ -w /dev/kvm ] && [ -w /dev/vhost-net ]'
	if ! unshare -rn sh -c "$probe" >/dev/null 2>&1; then
		echo "skip lossy network: no user namespaces, multiqueue tap devices, netem, ingress filters, KVM or vhost-net"
		return
	fi
	local output
	if output=$(timeout 300 unshare -rn ./bench/lossy.sh ${PROFILE:-} 2>&1); then
		echo "ok   lossy network: $(grep -o '[0-9]* bytes echoed.*' <<<"$output")"
	else
		echo "FAIL lossy network (unshare -rn bench/lossy.sh ${PROFILE:-})"
		tail -20 <<<"$output" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
}

# ipv6_check: configure IPv6 from a router advertisement, then by hand with IPv4 off, then by hand in an image built without IPv4, on a tap device in a user and network namespace (bench/ipv6.sh), where the host allows it: ping both addresses, and echo UDP and TCP over IPv6.
ipv6_check() {
	local probe='ip tuntap add dev probe mode tap multi_queue && sysctl -qw net.ipv6.conf.probe.accept_dad=0 && [ -w /dev/kvm ] && [ -w /dev/vhost-net ]'
	if ! unshare -rn sh -c "$probe" >/dev/null 2>&1; then
		echo "skip IPv6: no user namespaces, multiqueue tap devices, IPv6, KVM or vhost-net"
		return
	fi
	local output mode
	for mode in "" fixed ipv6-only; do
		if output=$(timeout 300 unshare -rn ./bench/ipv6.sh ${PROFILE:-} $mode 2>&1); then
			echo "ok   IPv6 ${mode:-autoconfigured}: $(grep -o 'IPv6 [^v]*' <<<"$output" | tail -1)"
		else
			echo "FAIL IPv6 ${mode:-autoconfigured} (unshare -rn bench/ipv6.sh ${PROFILE:-} $mode)"
			tail -20 <<<"$output" | sed 's/^/     /'
			failures=$((failures + 1))
		fi
	done
}

# exclusive_check: run the `exclusive` example as a proxy on a tap device in a user and network namespace (bench/exclusive.sh), over IPv4, over IPv6, and with two owners on four CPUs, where the host allows it. First check its Linux side against a model of the example, whose shards give the first clients to a worker that has not started (bench/exclusive_test.py).
exclusive_check() {
	local output mode
	if output=$(timeout 120 python3 bench/exclusive_test.py 2>&1); then
		echo "ok   exclusive proxy's Linux side: $(tail -1 <<<"$output")"
	else
		echo "FAIL exclusive proxy's Linux side (python3 bench/exclusive_test.py)"
		tail -20 <<<"$output" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
	local probe='ip tuntap add dev probe mode tap multi_queue && sysctl -qw net.ipv6.conf.probe.accept_dad=0 && [ -w /dev/kvm ] && [ -w /dev/vhost-net ]'
	if ! unshare -rn sh -c "$probe" >/dev/null 2>&1; then
		echo "skip exclusive proxy: no user namespaces, multiqueue tap devices, IPv6, KVM or vhost-net"
		return
	fi
	for mode in "" ipv6 fewer; do
		if output=$(timeout 300 unshare -rn ./bench/exclusive.sh ${PROFILE:-} $mode 2>&1); then
			echo "ok   exclusive proxy${mode:+, $mode}: $(grep '^verified' <<<"$output")"
		else
			echo "FAIL exclusive proxy${mode:+, $mode} (unshare -rn bench/exclusive.sh ${PROFILE:-} $mode)"
			tail -20 <<<"$output" | sed 's/^/     /'
			failures=$((failures + 1))
		fi
	done
}

# dns_check: look names up by DNS from a server on Linux, given by hand, advertised by a router, and given to an image built without IPv4, on a tap device in a user and network namespace (bench/dns.sh), where the host allows it.
dns_check() {
	local probe='ip tuntap add dev probe mode tap multi_queue && sysctl -qw net.ipv6.conf.probe.accept_dad=0 && [ -w /dev/kvm ] && [ -w /dev/vhost-net ]'
	if ! unshare -rn sh -c "$probe" >/dev/null 2>&1; then
		echo "skip DNS: no user namespaces, multiqueue tap devices, IPv6, KVM or vhost-net"
		return
	fi
	local output mode
	for mode in "" advertised ipv6-only; do
		if output=$(timeout 300 unshare -rn ./bench/dns.sh ${PROFILE:-} $mode 2>&1); then
			echo "ok   $(tail -1 <<<"$output")"
		else
			echo "FAIL DNS ${mode:-given} (unshare -rn bench/dns.sh ${PROFILE:-} $mode)"
			tail -20 <<<"$output" | sed 's/^/     /'
			failures=$((failures + 1))
		fi
	done
}

# gce_check: boot as Google Compute Engine would, through UEFI on a network as GCP's, its MTU 1460 enforced, its DHCP server's /32 lease and its DHCPv6 server's /128, on a tap device in a user and network namespace (bench/gce.sh), where the host allows it and OVMF is found.
gce_check() {
	local probe='ip tuntap add dev probe mode tap multi_queue && sysctl -qw net.ipv6.conf.probe.accept_dad=0 && tc qdisc add dev probe clsact && tc filter add dev probe ingress protocol ip basic match "cmp(u16 at 2 layer network gt 1460)" action drop && tc filter add dev probe ingress protocol ipv6 basic match "cmp(u16 at 4 layer network gt 1420)" action drop && [ -w /dev/kvm ] && [ -w /dev/vhost-net ]'
	if ! ovmf_found || ! unshare -rn sh -c "$probe" >/dev/null 2>&1; then
		echo "skip GCE: no user namespaces, multiqueue tap devices, IPv6 sysctls, tc filters, KVM, vhost-net or OVMF"
		return
	fi
	local output
	if output=$(timeout 300 unshare -rn ./bench/gce.sh ${PROFILE:-} 2>&1); then
		echo "ok   GCE, locally: $(tail -1 <<<"$output" | sed 's/^gce: //')"
	else
		echo "FAIL GCE, locally (unshare -rn bench/gce.sh ${PROFILE:-})"
		tail -20 <<<"$output" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
}

# platform_check NAME QUEUES [VARIABLE=VALUE...]: on another platform, which the environment given selects: exit statuses, and IPv6 and DNS through its virtio-net device, on a tap device of QUEUES (`multi_queue`, or none) in a user and network namespace (bench/ipv6.sh, bench/dns.sh).
platform_check() {
	local name="$1" queues="$2"
	shift 2
	local output features
	features=$(features_of "$@")
	for example in "0 hello" "70 overflow"; do
		local expected="${example%% *}" program="${example#* }"
		output=$(env "$@" BASE_KERNEL_CPUS=2 timeout 120 cargo boot -q ${PROFILE:-} $features -p base-kernel-system --example "$program" 2>&1 </dev/null)
		local actual=$?
		if [ "$actual" -eq "$expected" ]; then
			echo "ok   $name: $program on 2 CPUs: status $actual"
		else
			echo "FAIL $name: $program on 2 CPUs: status $actual, expected $expected"
			tail -20 <<<"$output" | sed 's/^/     /'
			failures=$((failures + 1))
		fi
	done
	local probe="ip tuntap add dev probe mode tap $queues && sysctl -qw net.ipv6.conf.probe.accept_dad=0 && [ -w /dev/kvm ]"
	if ! unshare -rn sh -c "$probe" >/dev/null 2>&1; then
		echo "skip $name's network: no user namespaces, tap devices, IPv6 or KVM"
		return
	fi
	for check in "ipv6.sh" "ipv6.sh fixed" "dns.sh"; do
		if output=$(env "$@" timeout 300 unshare -rn ./bench/$check ${PROFILE:-} 2>&1); then
			echo "ok   $name: $check: $(tail -1 <<<"$output" | cut -c1-80)"
		else
			echo "FAIL $name: $check ($* unshare -rn bench/$check ${PROFILE:-})"
			tail -20 <<<"$output" | sed 's/^/     /'
			failures=$((failures + 1))
		fi
	done
}

# monitor_check NAME VMM VARIABLE: the platform checks under another virtual machine monitor, where one is found (its binary in VARIABLE, or VMM on the PATH).
monitor_check() {
	local name="$1" vmm="$2" variable="$3"
	local binary="${!variable:-$(command -v "$vmm" || true)}"
	if [ -z "$binary" ] || [ ! -x "$binary" ]; then
		echo "skip $name: none found ($variable)"
		return
	fi
	# Firecracker's device has one queue pair, and its harnesses' tap devices one queue.
	local queues=multi_queue
	[ "$vmm" != firecracker ] || queues=""
	# Built for the monitor alone, as its platform's feature says.
	platform_check "$name" "$queues" BASE_KERNEL_VMM="$vmm" "$variable=$binary" BASE_KERNEL_FEATURES="--no-default-features --features platform-$vmm"
}

# ovmf_found: whether OVMF's code and variables are where run.sh looks.
ovmf_found() {
	local pair
	for pair in "${BASE_KERNEL_OVMF_CODE:-}:${BASE_KERNEL_OVMF_VARS:-}" /usr/share/edk2/x64/OVMF_CODE.4m.fd:/usr/share/edk2/x64/OVMF_VARS.4m.fd \
		/usr/share/OVMF/OVMF_CODE_4M.fd:/usr/share/OVMF/OVMF_VARS_4M.fd /usr/share/edk2/ovmf/OVMF_CODE.fd:/usr/share/edk2/ovmf/OVMF_VARS.fd \
		/usr/share/OVMF/OVMF_CODE.fd:/usr/share/OVMF/OVMF_VARS.fd; do
		if [ -r "${pair%%:*}" ] && [ -r "${pair#*:}" ]; then
			return 0
		fi
	done
	return 1
}

# uefi_check: the platform checks booting as the clouds do, through UEFI firmware (OVMF) from a disk image with base-kernel's loader, where OVMF is found.
uefi_check() {
	if ! ovmf_found; then
		echo "skip UEFI: no OVMF firmware (BASE_KERNEL_OVMF_CODE, BASE_KERNEL_OVMF_VARS)"
		return
	fi
	platform_check UEFI multi_queue BASE_KERNEL_BOOT=uefi BASE_KERNEL_FEATURES="--no-default-features --features platform-qemu"
}

# heap_cache_check [ARCHITECTURE]: the heap cache, built for ARCHITECTURE (x86_64 by default): a `heap-cache=` it cannot parse fails the boot with status 71, saying why, on aarch64 too, where the device tree's is read before the console is up, and one it can is said in the boot log; a CPU that finds the heap exhausted takes the free blocks another idle CPU's cache holds (the `heap` example), by default and with the cache off; and an image with `heap-statistics` prints its table at exit.
heap_cache_check() {
	local architecture="${1:-x86_64}" where="" check status cpus parameters example features pattern output actual name
	[ "$architecture" = x86_64 ] || where=" ($architecture)"
	local checks=(
		"71|2|heap-cache=bogus|hello||cannot parse heap-cache=bogus: give \`off\`"
		"0|2|heap-cache=16K|hello||heap cache of blocks up to 16 KiB, at most"
		"0|2||heap|heap-statistics|heap: cache of blocks up to 64 KiB"
		"0|2|heap-cache=off|heap||no heap cache, as \`heap-cache=off\` asks"
		"0|4||heap||ok   reclaim:"
	)
	[ "$architecture" = x86_64 ] && checks+=("0|2||heap||ok   reclaim:")
	for check in "${checks[@]}"; do
		IFS='|' read -r status cpus parameters example features pattern <<<"$check"
		name="heap cache$where: $example on $cpus CPUs${parameters:+, $parameters}${features:+, with $features}"
		output=$(BASE_KERNEL_CPUS="$cpus" BASE_KERNEL_PARAMETERS="$parameters" timeout 300 \
			cargo run -q ${PROFILE:-} --target "$architecture-unknown-hermit" -p base-kernel-system ${features:+--features "$features"} --example "$example" 2>&1)
		actual=$?
		if [ "$actual" -eq "$status" ] && grep -qF -- "$pattern" <<<"$output"; then
			echo "ok   $name: status $actual"
		else
			echo "FAIL $name: status $actual, expected $status, with \"$pattern\""
			echo "$output" | tail -20 | sed 's/^/     /'
			failures=$((failures + 1))
		fi
	done
}

# image_check: make a disk image of `hello` (crates/image), and check its partition with `fsck.fat`, where it is found, as firmware and other tools would read it.
image_check() {
	if ! command -v fsck.fat >/dev/null; then
		echo "skip disk image: no fsck.fat"
		return
	fi
	local directory output target profile=debug
	directory=$(mktemp -d)
	[ -z "${PROFILE:-}" ] || profile=release
	target=$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
	if output=$(cargo build -q ${PROFILE:-} --target x86_64-unknown-hermit -p base-kernel-system --example hello 2>&1 &&
		cargo build -q -p base-kernel-boot --target x86_64-unknown-uefi 2>&1 &&
		cargo run -q -p base-kernel-image -- --loader "$target/x86_64-unknown-uefi/debug/base-kernel-boot.efi" \
			--kernel "$target/x86_64-unknown-hermit/$profile/examples/hello" \
			--command-line "-- check" --output "$directory/disk.raw" 2>&1 &&
		dd if="$directory/disk.raw" of="$directory/partition.raw" bs=1M skip=1 count=$(($(stat -c %s "$directory/disk.raw") / 1048576 - 2)) status=none &&
		fsck.fat -n "$directory/partition.raw" 2>&1); then
		echo "ok   disk image: $(tail -1 <<<"$output" | sed 's|.*partition.raw: ||')"
	else
		echo "FAIL disk image"
		tail -20 <<<"$output" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
	rm -rf "$directory"
}

# aarch64_check: boot the examples and the conformance suites built for aarch64, in QEMU's `virt` machine, emulated on any other host, where qemu-system-aarch64 and Hermit's aarch64 standard library are found: `hello` on 1 CPU, `threads` on 4, `overflow`'s fault reported as a thread's stack overflowing, the network leased by DHCP and echoing TCP (`dhcp_check`), the profiler sampling (`profile_check`), and Ctrl-C raising SIGINT (`interrupt_check`), booted directly and, where AAVMF, aarch64's UEFI firmware, is found, through UEFI, as GCP's Axion machines boot, the machine then described by ACPI's tables, and every conformance case on 2 CPUs.
# Skipped without them, but for `--aarch64`, which asks for these checks alone and fails without them.
aarch64_check() {
	local missing=""
	if ! command -v qemu-system-aarch64 >/dev/null; then
		missing="no qemu-system-aarch64"
	elif [ ! -d "$(rustc --print sysroot)/lib/rustlib/aarch64-unknown-hermit" ]; then
		missing="no standard library for aarch64-unknown-hermit (rust-std-hermit)"
	fi
	if [ -n "$missing" ] && [ -n "$AARCH64_ONLY" ]; then
		echo "FAIL aarch64: $missing"
		failures=$((failures + 1))
		return
	elif [ -n "$missing" ]; then
		echo "skip aarch64: $missing"
		return
	fi
	local check status cpus package example output actual
	for check in "0 1 base-kernel-system hello" "0 4 base-kernel-system threads" "70 2 base-kernel-system overflow" "0 4 base-kernel-system service" "0 4 base-kernel-system exclusive" "0 4 base-kernel rescue"; do
		read -r status cpus package example <<<"$check"
		output=$(BASE_KERNEL_CPUS="$cpus" BASE_KERNEL_PARAMETERS="env=GREETING=hello" timeout 300 \
			cargo run -q ${PROFILE:-} --target aarch64-unknown-hermit -p "$package" --example "$example" 2>&1)
		actual=$?
		if [ "$actual" -eq "$status" ] && { [ "$example" != overflow ] || grep -q "a thread overflowed its stack" <<<"$output"; }; then
			echo "ok   aarch64: $example on $cpus CPUs: status $actual"
		else
			echo "FAIL aarch64: $example on $cpus CPUs: status $actual, expected $status"
			echo "$output" | tail -20 | sed 's/^/     /'
			failures=$((failures + 1))
		fi
	done
	heap_cache_check aarch64
	# The network, from the PCI device whose BARs the kernel placed, its MSI-X through the ITS.
	CHECK_TARGET=aarch64-unknown-hermit dhcp_check "aarch64" "BARs placed in the host bridge's windows"
	# The profiler, its interrupt as the device tree names it, threads behind the priority mask.
	profile_check aarch64
	# The console's input, its UART's interrupt as the device tree names it, routed through the distributor.
	CHECK_TARGET=aarch64-unknown-hermit interrupt_check aarch64
	# Through UEFI and the loader, the firmware's BARs, ACPI's CPUs started through PSCI, and MSI-X through the ITS by the IORT's device IDs; the loader and the disk's writer built first, so that their building is not the boot's wait.
	if [ -r /usr/share/edk2/aarch64/QEMU_EFI.fd ] || [ -r /usr/share/AAVMF/AAVMF_CODE.fd ] || [ -n "${BASE_KERNEL_AAVMF_CODE:-}" ]; then
		cargo build -q -p base-kernel-boot --target aarch64-unknown-uefi && cargo build -q -p base-kernel-image
		CHECK_TARGET=aarch64-unknown-hermit dhcp_check "aarch64, through UEFI" "booted through UEFI; ACPI's tables" BASE_KERNEL_BOOT=uefi
		# The profiler's interrupt, as the MADT names it.
		profile_check aarch64 BASE_KERNEL_BOOT=uefi
		# The console's interrupt, as the SPCR names it.
		CHECK_TARGET=aarch64-unknown-hermit interrupt_check "aarch64, through UEFI" BASE_KERNEL_BOOT=uefi
	elif [ -n "$AARCH64_ONLY" ]; then
		echo "FAIL aarch64: no AAVMF, aarch64's UEFI firmware (qemu-efi-aarch64, edk2-aarch64), for booting through UEFI"
		failures=$((failures + 1))
	else
		echo "skip aarch64 through UEFI: no AAVMF, aarch64's UEFI firmware"
	fi
	if BASE_KERNEL_TARGET=aarch64-unknown-hermit BASE_KERNEL_CPUS=2 CONFORMANCE_TIMEOUT=180 ./conformance.sh ${PROFILE:-} >/dev/null 2>&1; then
		echo "ok   aarch64: conformance on 2 CPUs"
	else
		echo "FAIL aarch64: conformance on 2 CPUs (BASE_KERNEL_TARGET=aarch64-unknown-hermit BASE_KERNEL_CPUS=2 ./conformance.sh ${PROFILE:-})"
		failures=$((failures + 1))
	fi
}

# profile_check [ARCHITECTURE [VARIABLE=VALUE...]]: profile the bench example, built for ARCHITECTURE (x86_64 by default) and booted as the variables say, under load, on QEMU's user-mode network, through its HTTP port, built with frame pointers, in a target directory of its own, as its flags differ, and before it boots, so that the wait is the boot's: each CPU's performance counter must sample, by its interrupts that threads take too, x86_64's non-maskable ones, aarch64's above the priority mask, none of them stray, some samples with their callers, and the samples be named with the program's ELF, where llvm-symbolizer is found; skipped where the CPU, as KVM gives it, has no counter the profiler uses.
profile_check() {
	local architecture="${1:-x86_64}"
	shift $(($# > 0 ? 1 : 0))
	local log profile port target="${CARGO_TARGET_DIR:-target}/frame-pointers" name="profile${1:+ ($architecture, $*)}"
	[ "$architecture" = x86_64 ] || [ $# -gt 0 ] || name="profile ($architecture)"
	log=$(mktemp)
	profile=$(mktemp)
	local flags="CARGO_TARGET_$(tr a-z A-Z <<<"$architecture")_UNKNOWN_HERMIT_RUSTFLAGS=$FRAME_POINTERS"
	local arguments=(--target "$architecture-unknown-hermit" -p base-kernel ${PROFILE:-} --features profiler --example bench)
	if ! env CARGO_TARGET_DIR="$target" "$flags" cargo build -q "${arguments[@]}" >"$log" 2>&1; then
		echo "FAIL $name: the bench example did not build"
		tail -20 "$log" | sed 's/^/     /'
		failures=$((failures + 1))
		rm -f "$log" "$profile"
		return
	fi
	# A port free now, as the host's kernel picks it, rather than a fixed one, which, in the ephemeral range, another program's connection may hold, or, outside it, another run of these checks. Linux binds port 0 to an odd port, and gives connections even ones first, so one is unlikely to take it before QEMU binds it.
	port=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
	env "$@" CARGO_TARGET_DIR="$target" "$flags" \
		BASE_KERNEL_CPUS=2 BASE_KERNEL_USER_NETWORK="hostfwd=tcp:127.0.0.1:$port-:8" \
		timeout 600 cargo run -q "${arguments[@]}" -- both 7 >"$log" 2>&1 </dev/null &
	local vm=$!
	for _ in $(seq 1 3000); do
		grep -q "serving Http" "$log" && break
		sleep 0.1
	done
	local started
	started=$(curl -s --max-time 10 "http://127.0.0.1:$port/profile/start?rate=2000")
	if [[ "$started" != started* ]]; then
		kill "$vm" 2>/dev/null
		wait "$vm" 2>/dev/null
		if grep -q "serving Http" "$log"; then
			echo "skip $name: ${started:-no answer}"
		else
			echo "FAIL $name: the bench example did not start"
			tail -20 "$log" | sed 's/^/     /'
			failures=$((failures + 1))
		fi
		rm -f "$log" "$profile"
		return
	fi
	# Requests on four connections, pipelined, for 3 s, to keep both CPUs busy.
	PORT=$port python3 -I - <<'LOAD'
import os, socket, threading, time
def load():
    connection = socket.create_connection(("127.0.0.1", int(os.environ["PORT"])), timeout=10)
    end = time.time() + 3
    while time.time() < end:
        connection.sendall(b"GET / HTTP/1.1\r\nHost: bench\r\n\r\n" * 8)
        answered = 0
        while answered < 8:
            answered += connection.recv(65536).count(b"Hello, world!")
threads = [threading.Thread(target=load) for _ in range(4)]
[thread.start() for thread in threads]
[thread.join() for thread in threads]
LOAD
	curl -s --max-time 10 "http://127.0.0.1:$port/profile/stop" >"$profile"
	kill "$vm" 2>/dev/null
	wait "$vm" 2>/dev/null
	local problems=() samples stray
	samples=$(awk '$1 == "cpu" { total += $3 } END { print total + 0 }' "$profile")
	stray=$(awk '$1 == "cpu" { total += $5 } END { print total + 0 }' "$profile")
	[ "$samples" -gt 0 ] || problems+=("no samples")
	[ "$stray" -eq 0 ] || problems+=("$stray stray interrupts")
	grep -q "^0x[0-9a-f]*,0x" "$profile" || problems+=("no sample with its callers")
	local named="" build=debug
	[ -n "${PROFILE:-}" ] && build=release
	local elf="$target/$architecture-unknown-hermit/$build/examples/bench"
	if command -v "${LLVM_SYMBOLIZER:-llvm-symbolizer}" >/dev/null; then
		named=$(python3 -I bench/profile.py "$elf" "$profile" --top 10 2>&1) || problems+=("naming failed: $(tail -1 <<<"$named")")
		grep -q "base_kernel" <<<"$named" || problems+=("no function of the kernel's named")
	fi
	if [ ${#problems[@]} -eq 0 ]; then
		echo "ok   $name on 2 CPUs: $samples samples, $(grep -c '^cpu' "$profile") CPUs, none stray, $(grep -c '^0x[0-9a-f]*,0x' "$profile") stacks with callers${named:+; named}"
	else
		echo "FAIL $name: ${problems[*]}"
		head -8 "$profile" | sed 's/^/     /'
		tail -10 "$log" | sed 's/^/     /'
		failures=$((failures + 1))
	fi
	rm -f "$log" "$profile"
}

PROFILE=""
AARCH64_ONLY=""
for argument in "$@"; do
	case "$argument" in
	--release) PROFILE=--release ;;
	--aarch64) AARCH64_ONLY=1 ;;
	*)
		echo "test.sh: unknown argument $argument" >&2
		exit 2
		;;
	esac
done
# Frame pointers, for the profiler's stacks: added to the hermit target's flags (.cargo/config.toml), which cargo keeps.
FRAME_POINTERS="-C force-frame-pointers=yes"
# Each check says which image it builds; one given from outside would build some of them differently from the rest.
unset BASE_KERNEL_FEATURES
TAP="${BASE_KERNEL_TEST_TAP:-bktap0}"
ADDRESS="${BASE_KERNEL_TEST_ADDRESS:-10.77.0.2}"
HOST_ADDRESS="${BASE_KERNEL_TEST_HOST_ADDRESS:-10.77.0.1}"
# An address on the tap's network with no host.
ABSENT_ADDRESS="${BASE_KERNEL_TEST_ABSENT_ADDRESS:-10.77.0.99}"

if [ -n "$AARCH64_ONLY" ]; then
	aarch64_check
	[ "$failures" -eq 0 ]
	exit
fi

# The protocols, on the host.
if cargo test -q -p base-kernel-net >/dev/null 2>&1; then
	echo "ok   base-kernel-net: protocol tests on the host"
else
	echo "FAIL base-kernel-net: protocol tests on the host (cargo test -p base-kernel-net)"
	failures=$((failures + 1))
fi

expect 0 1 base-kernel-system hello first second
expect 0 4 base-kernel-system hello
expect 0 4 base-kernel-system exclusive
for cpus in 1 2 4 8; do
	expect 0 "$cpus" base-kernel-system threads
done
# A service is called on an idle CPU while the CPU of its last call runs a thread (`thread::service`).
for cpus in 2 4; do
	expect 0 "$cpus" base-kernel-system service
done
expect 70 2 base-kernel-system overflow
for cpus in 1 4 8; do
	expect 0 "$cpus" base-kernel smoke
done
# Stall rescue reaches a worker stuck on any CPU, from another CPU's service thread (`thread::service`).
for cpus in 2 4; do
	expect 0 "$cpus" base-kernel rescue
done
# Without the TSC-deadline timer, as on GCP's E2 machines: the local APIC's one-shot timer, its rate measured at boot, wakes the CPUs for the executor's timers.
for cpus in 1 4; do
	BASE_KERNEL_CPU_FEATURES=-tsc-deadline expect 0 "$cpus" base-kernel smoke
done
# The conformance suites, one boot per case.
for cpus in 2 4; do
	if BASE_KERNEL_CPUS="$cpus" ./conformance.sh ${PROFILE:-} >/dev/null 2>&1; then
		echo "ok   conformance on $cpus CPUs"
	else
		echo "FAIL conformance on $cpus CPUs (BASE_KERNEL_CPUS=$cpus ./conformance.sh ${PROFILE:-})"
		failures=$((failures + 1))
	fi
done

# The selector in an image built without IPv4.
if BASE_KERNEL_CPUS=2 timeout 300 cargo test -q ${PROFILE:-} --target x86_64-unknown-hermit --no-default-features --features all-platforms --test ipv6_only 2>&1 | grep -q "test result: ok. 1 passed"; then
	echo "ok   without IPv4: its sockets and mapped addresses refused, IPv6 served"
else
	echo "FAIL without IPv4 (BASE_KERNEL_CPUS=2 cargo test ${PROFILE:-} --target x86_64-unknown-hermit --no-default-features --features all-platforms --test ipv6_only)"
	failures=$((failures + 1))
fi

heap_cache_check
dhcp_check
# As GCP's E2 machines are: without an MCFG (i440FX), so PCI is found through the legacy ports, with a legacy virtio-net device without ANY_LAYOUT, as GCP's, so that each frame's header goes in a descriptor of its own, here without mergeable buffers too, for the shorter header, and received headers in their own descriptors, and without the TSC-deadline timer.
dhcp_check "as on GCE" "legacy configuration ports|virtio-net: a legacy device, without ANY_LAYOUT|runs one-shot" \
	BASE_KERNEL_FEATURES="--no-default-features --features platform-gce" BASE_KERNEL_MACHINE=pc BASE_KERNEL_VIRTIO=legacy BASE_KERNEL_NET_OPTIONS=any_layout=off,mrg_rxbuf=off BASE_KERNEL_CPU_FEATURES=-tsc-deadline
mismatch_check
stop_check
profile_check
lossy_check
ipv6_check
dns_check
exclusive_check
monitor_check "Cloud Hypervisor" cloud-hypervisor BASE_KERNEL_CLOUD_HYPERVISOR
monitor_check Firecracker firecracker BASE_KERNEL_FIRECRACKER
image_check
uefi_check
gce_check
aarch64_check
if ip link show "$TAP" >/dev/null 2>&1; then
	for cpus in 1 4; do
		network_check "$cpus"
		send_check "$cpus"
	done
else
	echo "skip network: no tap device $TAP (see the readme)"
fi
[ "$failures" -eq 0 ]
