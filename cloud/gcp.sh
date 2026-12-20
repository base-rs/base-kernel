#!/usr/bin/env bash
# Boot an image on Google Compute Engine, and check it from here: cloud/gcp.sh [--dry-run] [--keep] [--bucket NAME] [--machine-type TYPE [--any-machine]] | --sweep [--dry-run] [--bucket NAME]
#
# With `gcloud` signed in, and a project and zone set (`gcloud config set project …`, `gcloud config set compute/zone …`): build the `network` example for release, for GCP alone (`platform-gce`, unless BASE_KERNEL_FEATURES gives cargo other arguments), make a disk image that boots it through UEFI (crates/boot, crates/image), sized in whole GiB and packed as GCP imports one (`disk.raw` in a sparse GNU tar, gzipped), upload it to a bucket of the project's (`PROJECT-images`, or `--bucket NAME`, made if missing; bucket names are global, so the project's ID keeps the default its own), make an image of it for UEFI, and boot an instance of it, e2-micro by default, on a 10 GB standard persistent disk, both of which GCP's free tier covers in us-central1, us-east1 and us-west1 (a warning says so elsewhere), though not the external IPv4 address beyond an hour a month, about $0.005 an hour, the image's storage while it exists, or egress beyond 1 GB a month, of which a run uses about 20 MB; with virtio-net, whose serial port's output GCE keeps, behind a firewall rule that admits this host's address alone. Then read its serial output until the program answers, and, from here, ping it and echo UDP and TCP through it. Everything made, but the bucket, is deleted at the end, unless `--keep`; the instance's serial output, the firmware's and the kernel's, is kept first, as it stands then, or else as it was when the program answered, in the target directory's `cloud/gcp/INSTANCE.serial.log` (`target/`, unless CARGO_TARGET_DIR moves it), and nothing failing there keeps the rest from being deleted. With `--dry-run`, print the `gcloud` commands, making nothing.
#
# So that nothing runs up a bill: the instance deletes itself after 30 minutes, whatever becomes of this script (`--max-run-duration`); everything made is named `base-kernel-test-…`, and the images and instances labelled `base-kernel-test=true`, so that `--sweep` finds and deletes what a failed run left; and machine types other than e2's small ones need `--any-machine`.
set -euo pipefail
cd "$(dirname "$0")/.."
dry="" keep="" sweep="" any="" machine=e2-micro bucket="" created=""
usage="usage: cloud/gcp.sh [--dry-run] [--keep] [--bucket NAME] [--machine-type TYPE [--any-machine]] | --sweep [--dry-run] [--bucket NAME]"
while [ $# -gt 0 ]; do
	case "$1" in
	--dry-run) dry=yes ;;
	--keep) keep=yes ;;
	--sweep) sweep=yes ;;
	--any-machine) any=yes ;;
	--machine-type)
		[ $# -ge 2 ] || { echo "$usage" >&2; exit 2; }
		machine="$2"
		shift
		;;
	--bucket)
		[ $# -ge 2 ] || { echo "$usage" >&2; exit 2; }
		bucket="gs://${2#gs://}"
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
# A standard persistent disk for e2's machines, which the free tier covers; others take their own default, as some offer none.
disk=()
case "$machine" in
e2-*) disk=(--boot-disk-type=pd-standard --boot-disk-size=10GB) ;;
esac
name="base-kernel-test-$(date +%Y%m%d-%H%M%S)"
bucket=${bucket:-"gs://$project-images"}
label=base-kernel-test=true

# What a run left behind: instances and images by their label, firewall rules, which have none, and objects by their names.
if [ -n "$sweep" ]; then
	# Each kind in turn, though listing another fails.
	{ gcloud compute instances list --filter="labels.base-kernel-test=true" --format="value(name,zone.basename())" || true; } |
		while read -r instance where; do
			cloud gcloud compute instances delete "$instance" --zone="$where" --quiet
		done
	for image in $(gcloud compute images list --no-standard-images --filter="labels.base-kernel-test=true" --format="value(name)" || true); do
		cloud gcloud compute images delete "$image" --quiet
	done
	for rule in $(gcloud compute firewall-rules list --filter="name~^base-kernel-test-" --format="value(name)" || true); do
		cloud gcloud compute firewall-rules delete "$rule" --quiet
	done
	for object in $(gcloud storage ls "$bucket/base-kernel-test-*" 2>/dev/null); do
		cloud gcloud storage rm "$object"
	done
	exit 0
fi

# This host's address, as the firewall rule admits it.
if [ -n "$dry" ]; then
	here=203.0.113.1
else
	here=$(curl -fsS https://checkip.amazonaws.com | tr -d '[:space:]')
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
		(
			mkdir -p "$logs" &&
				timeout 60 gcloud compute instances get-serial-port-output "$name" --zone="$zone" >"$log.part" 2>/dev/null &&
				mv "$log.part" "$log" &&
				{ echo "cloud/gcp.sh: serial output in $log" >&2 || true; }
		) || {
			rm -f "$log.part" 2>/dev/null
			# Failing that, what the wait for the program read.
			if cp "$directory/serial.log" "$log.part" 2>/dev/null && mv "$log.part" "$log"; then
				echo "cloud/gcp.sh: the serial output could not be read at the end; as it was when the program answered, in $log" >&2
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
		cloud gcloud storage rm "$bucket/$name.tar.gz" || true
	fi
	rm -rf "$directory"
}
trap cleanup EXIT

# The image: the network example, leased its address by DHCP, answering for ten minutes.
# For GCP alone (`platform-gce`), unless BASE_KERNEL_FEATURES gives cargo other arguments; set but empty, the default image, for every platform.
# shellcheck disable=SC2086
cargo build -q --release --target x86_64-unknown-hermit ${BASE_KERNEL_FEATURES---no-default-features --features platform-gce} --example network
cargo build -q --release -p base-kernel-boot --target x86_64-unknown-uefi
cargo run -q -p base-kernel-image -- \
	--loader "$target/x86_64-unknown-uefi/release/base-kernel-boot.efi" \
	--kernel "$target/x86_64-unknown-hermit/release/examples/network" \
	--command-line "-- 600" --size 1024 --output "$directory/disk.raw"
tar --format=oldgnu -Sczf "$directory/image.tar.gz" -C "$directory" disk.raw
echo "image: $(du -h "$directory/image.tar.gz" | cut -f1) packed, of $(du -h --apparent-size "$directory/disk.raw" | cut -f1)" >&2

[ -z "$dry" ] && gcloud storage buckets describe "$bucket" >/dev/null 2>&1 ||
	cloud gcloud storage buckets create "$bucket" --location="$region" --uniform-bucket-level-access
cloud gcloud storage cp "$directory/image.tar.gz" "$bucket/$name.tar.gz"
cloud gcloud compute images create "$name" --source-uri="$bucket/$name.tar.gz" --guest-os-features=UEFI_COMPATIBLE --labels="$label"
cloud gcloud compute firewall-rules create "$name" --network=default --direction=INGRESS \
	--allow=icmp,tcp:7,udp:7 --source-ranges="$here/32" --target-tags="$name"
created=$(date +%s.%N)
cloud gcloud compute instances create "$name" --zone="$zone" --machine-type="$machine" --image="$name" \
	"${disk[@]}" \
	--network-interface=nic-type=VIRTIO_NET --tags="$name" \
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
# Its serial output, until the program answers.
for _ in $(seq 1 60); do
	gcloud compute instances get-serial-port-output "$name" --zone="$zone" >"$directory/serial.log" 2>/dev/null || true
	grep -q "answering" "$directory/serial.log" && break
	sleep 2
done
grep -a "base-kernel" "$directory/serial.log" >&2 || true
grep -q "answering" "$directory/serial.log" || { echo "cloud/gcp.sh: the program did not answer" >&2; exit 1; }
seconds() { awk -v from="$1" -v to="$2" 'BEGIN { printf "%.1f", to - from }'; }
echo "cloud/gcp.sh: GCE took $(seconds "$created" "$running") s to say the instance runs; it answered pings $([ -n "$answered" ] && echo "$(seconds "$running" "$answered") s later" || echo "not within five minutes"); $(grep -ao "starting the program, [0-9.]* s after the machine started, [0-9.]* s after the kernel was entered" "$directory/serial.log" | head -1)" >&2
ping -c 5 -i 0.5 -W 2 "$address"
python3 -I bench/udp_echo.py "$address" 200 7 1460
# 16 MiB in bulk, each way, so that a run uses little of the free tier's egress.
python3 -I bench/tcp_echo.py "$address" 7 16
