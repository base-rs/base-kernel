#!/usr/bin/env bash
# Boot an image on Google Compute Engine, and check it from here: cloud/gcp.sh [--dry-run] [--keep] [--ipv6] [--gvnic] [--bucket NAME] [--machine-type TYPE [--any-machine]] [--pings COUNT] [--duration SECONDS] [--reset-at SECONDS] | --sweep [--dry-run] [--bucket NAME]
#
# With `gcloud` signed in, and a project and zone set (`gcloud config set project …`, `gcloud config set compute/zone …`): build the `network` example for release, for GCP alone (`platform-gce`, unless BASE_KERNEL_FEATURES gives cargo other arguments), make a disk image that boots it through UEFI (crates/boot, crates/image), sized in whole GiB and packed as GCP imports one (`disk.raw` in a sparse GNU tar, gzipped), upload it to a bucket of the project's (`PROJECT-images`, or `--bucket NAME`, made if missing; bucket names are global, so the project's ID keeps the default its own), make an image of it for UEFI, and boot an instance of it, e2-micro by default, on a 10 GB standard persistent disk, both of which GCP's free tier covers in us-central1, us-east1 and us-west1 (a warning says so elsewhere), though not the external IPv4 address beyond an hour a month, about $0.005 an hour, the image's storage while it exists, or egress beyond 1 GB a month, of which a run uses about 20 MB; with virtio-net, whose serial port's output GCE keeps, behind a firewall rule that admits this host's address alone. Then read its serial output until the program answers, and, once it has answered ten pings in a row, ping it and echo UDP and TCP through it. With `--ipv6`, the instance is on a network of the run's own, with a dual-stack subnet, IPv4 and an external IPv6 range, and a second firewall rule admitting this host's IPv6 address alone, and is checked over IPv6 too, at the address GCE's DHCPv6 leases it; the network, subnet and rule are deleted with the rest. With `--gvnic`, the image says it supports gVNIC, and the instance has it, Google's own NIC, instead of virtio-net. Everything made, but the bucket, is deleted at the end, unless `--keep`; the instance's serial output, the firmware's and the kernel's, is kept first, as it stands then, or else as it was after the last check, in the target directory's `cloud/gcp/INSTANCE.serial.log` (`target/`, unless CARGO_TARGET_DIR moves it), and nothing failing there keeps the rest from being deleted. With `--pings COUNT`, it is pinged COUNT times, not 5, over each family, before the echoes. The program answers for 1860 s, unless `--duration SECONDS` says otherwise: long enough for every check, which one outliving it fails, as a reset or a stall; and longer than the instance's 30 minutes, since a guest that powers itself off stops the instance, which clears its deletion, leaving it for `--sweep`. With `--reset-at SECONDS`, the program resets the network device that long after it starts, as a test of its recovery, which gVNIC's alone supports. With `--dry-run`, print the `gcloud` commands, making nothing.
#
# So that nothing runs up a bill: the instance deletes itself after 30 minutes, whatever becomes of this script (`--max-run-duration`); everything made is named `base-kernel-test-…`, and the images and instances labelled `base-kernel-test=true`, so that `--sweep` finds and deletes what a failed run left; and machine types other than e2's small ones need `--any-machine`.
set -euo pipefail
cd "$(dirname "$0")/.."
dry="" keep="" sweep="" any="" ipv6="" gvnic="" machine=e2-micro bucket="" created="" pings=5 duration=1860 reset=""
usage="usage: cloud/gcp.sh [--dry-run] [--keep] [--ipv6] [--gvnic] [--bucket NAME] [--machine-type TYPE [--any-machine]] [--pings COUNT] [--duration SECONDS] [--reset-at SECONDS] | --sweep [--dry-run] [--bucket NAME]"
while [ $# -gt 0 ]; do
	case "$1" in
	--dry-run) dry=yes ;;
	--keep) keep=yes ;;
	--sweep) sweep=yes ;;
	--any-machine) any=yes ;;
	--ipv6) ipv6=yes ;;
	--gvnic) gvnic=yes ;;
	--machine-type)
		[ $# -ge 2 ] || { echo "$usage" >&2; exit 2; }
		machine="$2"
		shift
		;;
	--reset-at)
		[ $# -ge 2 ] && [ "$2" -gt 0 ] 2>/dev/null || { echo "$usage" >&2; exit 2; }
		reset="$2"
		shift
		;;
	--duration)
		[ $# -ge 2 ] && [ "$2" -gt 0 ] 2>/dev/null || { echo "$usage" >&2; exit 2; }
		duration="$2"
		shift
		;;
	--pings)
		[ $# -ge 2 ] && [ "$2" -gt 0 ] 2>/dev/null || { echo "$usage" >&2; exit 2; }
		pings="$2"
		shift
		;;
	--bucket)
		[ $# -ge 2 ] || { echo "$usage" >&2; exit 2; }
		bucket="gs://${2#gs://}"
		# As the bucket's objects are named under it: without a trailing slash.
		bucket="${bucket%/}"
		shift
		;;
	*) echo "$usage" >&2; exit 2 ;;
	esac
	shift
done
case "$machine" in
e2-micro | e2-small | e2-medium) ;;
*) [ -n "$any" ] || { echo "cloud/gcp.sh: $machine costs more than e2's small machines; add --any-machine to use it" >&2; exit 2; } ;;
esac
# Each command that makes, uses or deletes something in the project: printed, and run unless dry.
cloud() {
	echo "+ $*" >&2
	[ -n "$dry" ] || "$@"
}
if command -v gcloud >/dev/null; then
	project=$(gcloud config get project 2>/dev/null)
	zone=$(gcloud config get compute/zone 2>/dev/null)
fi
# A dry run shows the commands even before gcloud is set up.
if [ -n "$dry" ]; then
	project=${project:-PROJECT} zone=${zone:-ZONE-a}
fi
if [ -z "${project:-}" ] || [ -z "${zone:-}" ]; then
	echo "cloud/gcp.sh: set a project and zone: gcloud config set project PROJECT; gcloud config set compute/zone ZONE" >&2
	exit 2
fi
region=${zone%-*}
case "$region" in
us-central1 | us-east1 | us-west1) ;;
*) echo "cloud/gcp.sh: $region is not one of the regions where GCP's free tier covers an e2-micro and its disk: us-central1, us-east1, us-west1" >&2 ;;
esac
# A standard persistent disk for e2's machines, which the free tier covers; Hyperdisk for those that boot from it alone, as C4's and Axion's do; others take their own default, as some offer none.
disk=()
case "$machine" in
e2-*) disk=(--boot-disk-type=pd-standard --boot-disk-size=10GB) ;;
c4-* | c4d-* | c4a-* | n4-* | n4a-*) disk=(--boot-disk-type=hyperdisk-balanced --boot-disk-size=4GB) ;;
esac
# The machine's architecture, aarch64 for Arm's (Axion's C4A and N4A, Ampere's T2A), which the image is built for, as a Linux arm64 Image the loader starts, and said to GCP.
arch=x86_64 architecture=X86_64
case "$machine" in
c4a-* | n4a-* | t2a-*) arch=aarch64 architecture=ARM64 ;;
esac
name="base-kernel-test-$(date +%Y%m%d-%H%M%S)"
bucket=${bucket:-"gs://$project-images"}
label=base-kernel-test=true

# What a run left behind: instances and images by their label; firewall rules, the uploaded images' objects, a benchmark's placement policies, and a dual-stack run's subnets and networks, which have none, by their names. Each kind in turn, though listing or deleting another fails, the objects, which cost, before the networks, which a deletion may leave in use for a while; and, if a deletion failed, saying so, to be run again.
if [ -n "$sweep" ]; then
	failed=""
	# Each kind's list, read whole before any is deleted: one that cannot be read, as when the sign-in has lapsed, is a failure too, not a project with nothing left.
	# `list VARIABLE COMMAND...`: the command's output into the variable, in this shell, so that a failure is counted.
	list() {
		local into="$1" output
		shift
		if output=$("$@"); then
			printf -v "$into" '%s' "$output"
		else
			echo "cloud/gcp.sh: could not list: $*" >&2
			failed=yes
			printf -v "$into" '%s' ""
		fi
	}
	list instances gcloud compute instances list --filter="labels.base-kernel-test=true" --format="value(name,zone.basename())"
	list images gcloud compute images list --no-standard-images --filter="labels.base-kernel-test=true" --format="value(name)"
	list rules gcloud compute firewall-rules list --filter="name~^base-kernel-test-" --format="value(name)"
	list subnets gcloud compute networks subnets list --filter="name~^base-kernel-test-" --format="value(name,region.basename())"
	list networks gcloud compute networks list --filter="name~^base-kernel-test-" --format="value(name)"
	list policies gcloud compute resource-policies list --filter="name~^base-kernel-test-" --format="value(name,region.basename())"
	# The bucket may not exist yet, which leaves no objects, and is no failure; but any other failure to read it is. Listing the bucket whole, which succeeds when it is empty, where a pattern matching nothing would fail.
	objects=""
	if missing=$(gcloud storage buckets describe "$bucket" --format="value(name)" 2>&1 >/dev/null); then
		list objects gcloud storage ls "$bucket"
		# The run's objects, and not a folder of the name, which `storage rm` would not delete.
		objects=$(grep -E "^$bucket/base-kernel-test-" <<<"$objects" | grep -v '/$' || true)
	elif ! grep -q "not found: 404" <<<"$missing"; then
		echo "cloud/gcp.sh: could not read the bucket $bucket: $missing" >&2
		failed=yes
	fi
	# Each deletion's input is nothing, so that none reads the list being worked through.
	while read -r instance where; do
		[ -z "$instance" ] || cloud gcloud compute instances delete "$instance" --zone="$where" --quiet </dev/null || failed=yes
	done <<<"$instances"
	for image in $images; do
		cloud gcloud compute images delete "$image" --quiet || failed=yes
	done
	for rule in $rules; do
		cloud gcloud compute firewall-rules delete "$rule" --quiet || failed=yes
	done
	for object in $objects; do
		cloud gcloud storage rm "$object" || failed=yes
	done
	# A benchmark's placement policies, once no instance uses them.
	while read -r policy where; do
		[ -z "$policy" ] || cloud gcloud compute resource-policies delete "$policy" --region="$where" --quiet </dev/null || failed=yes
	done <<<"$policies"
	# A dual-stack run's subnets, and then their networks, once nothing uses them.
	while read -r subnet where; do
		[ -z "$subnet" ] || cloud gcloud compute networks subnets delete "$subnet" --region="$where" --quiet </dev/null || failed=yes
	done <<<"$subnets"
	for network in $networks; do
		cloud gcloud compute networks delete "$network" --quiet || failed=yes
	done
	[ -z "$failed" ] || { echo "cloud/gcp.sh: some listings or deletions failed; run --sweep again once what holds them is gone" >&2; exit 1; }
	exit 0
fi

# This host's address, as the firewall rule admits it, and with --ipv6, its IPv6 address, which the IPv6 rule admits.
if [ -n "$dry" ]; then
	here=203.0.113.1 here6=2001:db8::1
else
	here=$(curl -fsS https://checkip.amazonaws.com | tr -d '[:space:]')
	if [ -n "$ipv6" ]; then
		here6=$(curl -6 -fsS https://api64.ipify.org | tr -d '[:space:]' || true)
		case "$here6" in
		*:*) ;;
		*) echo "cloud/gcp.sh: --ipv6 needs this host to reach the internet over IPv6" >&2; exit 2 ;;
		esac
	fi
fi
# Cargo's target directory, for the image's parts, and for each run's serial output, the firmware's and the kernel's, kept under the instance's name, where git ignores it.
target=$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
[ -n "$target" ] || { echo "cloud/gcp.sh: cargo metadata names no target directory" >&2; exit 1; }
logs="$target/cloud/gcp"
log="$logs/$name.serial.log"
directory=$(mktemp -d)

cleanup() {
	# The instance's serial output as it stands at the end, before the instance goes, if it was made: within a minute, and in a subshell whose every failure is caught, so that nothing here keeps what follows from deleting what was made.
	if [ -z "$dry" ] && [ -n "$created" ]; then
		# Whether it still runs: a kernel that faulted powers it off, and GCE then gives no serial output.
		local status
		# GCE says a guest that has powered off still runs for up to 2 minutes; its serial output, empty, says so sooner.
		if status=$(timeout 30 gcloud compute instances describe "$name" --zone="$zone" --format='value(status)' 2>/dev/null); then
			echo "cloud/gcp.sh: GCE says the instance is $status at the end" >&2
		else
			echo "cloud/gcp.sh: GCE did not say how the instance is at the end" >&2
		fi
		(
			mkdir -p "$logs" &&
				timeout 60 gcloud compute instances get-serial-port-output "$name" --zone="$zone" >"$log.part" 2>/dev/null &&
				grep -q "base-kernel" "$log.part" &&
				mv "$log.part" "$log" &&
				{ echo "cloud/gcp.sh: serial output in $log" >&2 || true; }
		) || {
			rm -f "$log.part" 2>/dev/null
			# Failing that, what the wait for the program read.
			if cp "$directory/serial.log" "$log.part" 2>/dev/null && mv "$log.part" "$log"; then
				echo "cloud/gcp.sh: the serial output could not be read at the end, as when the guest has powered off; as it was after the last check, in $log" >&2
			else
				rm -f "$log.part" 2>/dev/null
				echo "cloud/gcp.sh: no serial output kept" >&2
			fi
		} || true
	fi
	if [ -z "$keep" ]; then
		cloud gcloud compute instances delete "$name" --zone="$zone" --quiet || true
		cloud gcloud compute images delete "$name" --quiet || true
		cloud gcloud compute firewall-rules delete "$name" --quiet || true
		# A dual-stack run's own rule, subnet and network, which the instance's deletion has freed.
		if [ -n "$ipv6" ]; then
			cloud gcloud compute firewall-rules delete "$name-6" --quiet || true
			cloud gcloud compute networks subnets delete "$name" --region="$region" --quiet || true
			cloud gcloud compute networks delete "$name" --quiet || true
		fi
		cloud gcloud storage rm "$bucket/$name.tar.gz" || true
	fi
	rm -rf "$directory"
}
trap cleanup EXIT

# The image: the network example, leased its address by DHCP, answering for `--duration` seconds.
# For GCP alone (`platform-gce`), unless BASE_KERNEL_FEATURES gives cargo other arguments; set but empty, the default image, for every platform.
# shellcheck disable=SC2086
cargo build -q --release --target "$arch-unknown-hermit" ${BASE_KERNEL_FEATURES---no-default-features --features platform-gce} --example network
cargo build -q --release -p base-kernel-boot --target "$arch-unknown-uefi"
kernel="$target/$arch-unknown-hermit/release/examples/network"
# On aarch64, flattened, as crates/system/run.sh flattens it, with BASE_KERNEL_OBJCOPY, or `llvm-objcopy`, or the toolchain's.
if [ "$arch" = aarch64 ]; then
	objcopy="${BASE_KERNEL_OBJCOPY:-$(command -v llvm-objcopy || echo "$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-objcopy")}"
	"$objcopy" -O binary "$kernel" "$directory/kernel"
	kernel="$directory/kernel"
fi
cargo run -q -p base-kernel-image -- \
	--loader "$target/$arch-unknown-uefi/release/base-kernel-boot.efi" \
	--kernel "$kernel" \
	--command-line "-- $duration${reset:+ reset=$reset}" --size 1024 --output "$directory/disk.raw"
tar --format=oldgnu -Sczf "$directory/image.tar.gz" -C "$directory" disk.raw
echo "image: $(du -h "$directory/image.tar.gz" | cut -f1) packed, of $(du -h --apparent-size "$directory/disk.raw" | cut -f1)" >&2

[ -z "$dry" ] && gcloud storage buckets describe "$bucket" >/dev/null 2>&1 ||
	cloud gcloud storage buckets create "$bucket" --location="$region" --uniform-bucket-level-access
cloud gcloud storage cp "$directory/image.tar.gz" "$bucket/$name.tar.gz"
# With --gvnic, an image that says it supports gVNIC, as an instance with it needs, and the instance's NIC.
features=UEFI_COMPATIBLE nic=VIRTIO_NET
if [ -n "$gvnic" ]; then
	features=UEFI_COMPATIBLE,GVNIC nic=GVNIC
fi
cloud gcloud compute images create "$name" --source-uri="$bucket/$name.tar.gz" --guest-os-features="$features" --architecture="$architecture" --labels="$label"
# The default network, IPv4's alone; or, with --ipv6, a network of the run's own, whose subnet has an external IPv6 range too, as GCP's dual-stack subnets do, which GCE's DHCPv6 leases from.
network=default
interface="nic-type=$nic"
if [ -n "$ipv6" ]; then
	network="$name"
	interface="nic-type=$nic,subnet=$name,stack-type=IPV4_IPV6,ipv6-network-tier=PREMIUM"
	cloud gcloud compute networks create "$name" --subnet-mode=custom
	cloud gcloud compute networks subnets create "$name" --network="$name" --region="$region" \
		--range=10.128.0.0/20 --stack-type=IPV4_IPV6 --ipv6-access-type=EXTERNAL
	# ICMPv6 is protocol 58.
	cloud gcloud compute firewall-rules create "$name-6" --network="$name" --direction=INGRESS \
		--allow=58,tcp:7,udp:7 --source-ranges="$here6/128" --target-tags="$name"
fi
cloud gcloud compute firewall-rules create "$name" --network="$network" --direction=INGRESS \
	--allow=icmp,tcp:7,udp:7 --source-ranges="$here/32" --target-tags="$name"
created=$(date +%s.%N)
cloud gcloud compute instances create "$name" --zone="$zone" --machine-type="$machine" --image="$name" \
	"${disk[@]}" \
	--network-interface="$interface" --tags="$name" \
	--no-shielded-secure-boot --labels="$label" \
	--max-run-duration=30m --instance-termination-action=DELETE
[ -z "$dry" ] || exit 0
running=$(date +%s.%N)
address=$(gcloud compute instances describe "$name" --zone="$zone" --format='get(networkInterfaces[0].accessConfigs[0].natIP)')
echo "instance $name at $address" >&2

[ -n "$address" ] || { echo "cloud/gcp.sh: the instance has no external address" >&2; exit 1; }
# How long it takes to answer: pinged every second and a half at most, from when GCE says it runs, for up to five minutes.
answered=""
deadline=$((SECONDS + 300))
while [ "$SECONDS" -lt "$deadline" ]; do
	if ping -c 1 -W 1 "$address" >/dev/null 2>&1; then
		answered=$(date +%s.%N)
		break
	fi
	sleep 0.5
done
# And until it answers ten in a row, for up to two minutes more, before it is measured: on C3, the replies to several seconds of pings were lost, though the kernel had sent them, having answered once, until about 15 s after GCE said the instance ran: GCE's network still settling, it seems, which no Linux, still booting then, would show, though not yet shown to be. Watch how long it takes, which a driver's losing early replies would lengthen.
settled=""
if [ -n "$answered" ]; then
	streak=0
	deadline=$((SECONDS + 120))
	while [ "$SECONDS" -lt "$deadline" ]; do
		if ping -c 1 -W 1 "$address" >/dev/null 2>&1; then
			streak=$((streak + 1))
			[ "$streak" -lt 10 ] || { settled=$(date +%s.%N); break; }
			sleep 0.2
		else
			streak=0
		fi
	done
fi
# Its serial output, until the program answers.
for _ in $(seq 1 60); do
	gcloud compute instances get-serial-port-output "$name" --zone="$zone" >"$directory/serial.log" 2>/dev/null || true
	grep -q "answering" "$directory/serial.log" && break
	sleep 2
done
grep -a "base-kernel" "$directory/serial.log" >&2 || true
grep -q "answering" "$directory/serial.log" || { echo "cloud/gcp.sh: the program did not answer" >&2; exit 1; }
seconds() { awk -v from="$1" -v to="$2" 'BEGIN { printf "%.1f", to - from }'; }
echo "cloud/gcp.sh: GCE took $(seconds "$created" "$running") s to say the instance runs; it answered pings $([ -n "$answered" ] && echo "$(seconds "$running" "$answered") s later" || echo "not within five minutes"), $([ -n "$settled" ] && echo "ten in a row $(seconds "$running" "$settled") s after it ran" || echo "never ten in a row"); $(grep -ao "starting the program, [0-9.]* s after the machine started, [0-9.]* s after the kernel was entered" "$directory/serial.log" | head -1)" >&2
# COUNT pings, 5 unless `--pings` says, a fifth of a second apart, before anything else: answered from the receive path, which drops replies it has no room for rather than waiting, so that many more than a transmit queue's buffers show it gets them back without a sender waiting for room. At most one in a hundred lost.
pings() {
	local output received
	output=$(ping "$@" -c "$pings" -i 0.2 -W 2) || true
	echo "$output" | tail -3
	# Which went unanswered, by the replies, so that a stall, a run of them, can be told from a lossy path's scattered few.
	local unanswered
	unanswered=$(echo "$output" | awk -v count="$pings" '/bytes from/ && match($0, /icmp_seq=[0-9]+/) { seen[substr($0, RSTART + 9, RLENGTH - 9)] = 1 } END { for (i = 1; i <= count; i++) if (!(i in seen)) printf "%d ", i }')
	[ -z "$unanswered" ] || echo "unanswered: $unanswered"
	received=$(echo "$output" | grep -o '[0-9]* received' | cut -d' ' -f1) || true
	[ "${received:-0}" -ge $((pings - pings / 100)) ] || { echo "cloud/gcp.sh: ${received:-0} of $pings pings answered" >&2; return 1; }
}
# Each check, then the serial output as it stands, so that a kernel that fails one, and powers the instance off, leaves what it said.
check() {
	local status=0
	"$@" || status=$?
	timeout 60 gcloud compute instances get-serial-port-output "$name" --zone="$zone" >"$directory/serial.part" 2>/dev/null &&
		grep -q "base-kernel" "$directory/serial.part" &&
		mv "$directory/serial.part" "$directory/serial.log" || true
	return "$status"
}
# The TCP segments with bad checksums this host counts meanwhile, which a device's cutting bursts wrongly would make: said at the end, where nstat is.
csum_errors() { nstat -az TcpInCsumErrors 2>/dev/null | awk '/TcpInCsumErrors/ { print $2 }'; }
before=$(csum_errors || true)
check pings "$address"
check python3 -I bench/udp_echo.py "$address" 200 7 1460
# 16 MiB in bulk, each way, so that a run uses little of the free tier's egress.
check python3 -I bench/tcp_echo.py "$address" 7 16
# Over IPv6, with --ipv6: at the address GCE's DHCPv6 leases, once the kernel has it, as its serial output says.
if [ -n "$ipv6" ]; then
	address6=$(gcloud compute instances describe "$name" --zone="$zone" --format='get(networkInterfaces[0].ipv6AccessConfigs[0].externalIpv6)')
	# As it is usually written, `::` for the zeros, as the kernel's log writes it.
	address6=$(python3 -I -c 'import ipaddress, sys; print(ipaddress.ip_address(sys.argv[1]) if sys.argv[1] else "")' "$address6")
	[ -n "$address6" ] || { echo "cloud/gcp.sh: the instance has no external IPv6 address" >&2; exit 1; }
	echo "instance $name at $address6" >&2
	answered6=""
	deadline=$((SECONDS + 120))
	while [ "$SECONDS" -lt "$deadline" ]; do
		if ping -6 -c 1 -W 1 "$address6" >/dev/null 2>&1; then
			answered6=yes
			break
		fi
		sleep 0.5
	done
	gcloud compute instances get-serial-port-output "$name" --zone="$zone" 2>/dev/null | grep -a "network IPv6" >&2 || true
	[ -n "$answered6" ] || { echo "cloud/gcp.sh: $address6 did not answer pings within two minutes" >&2; exit 1; }
	check pings -6 "$address6"
	check python3 -I bench/udp_echo.py "$address6" 200 7 1460
	check python3 -I bench/tcp_echo.py "$address6" 7 16
fi
after=$(csum_errors || true)
[ -z "$before" ] || [ -z "$after" ] || echo "cloud/gcp.sh: this host counted $((after - before)) TCP segments with bad checksums during the checks" >&2
