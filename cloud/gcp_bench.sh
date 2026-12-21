#!/usr/bin/env bash
# Measure our kernel against Linux on Google Compute Engine, from a client in the same zone: cloud/gcp_bench.sh [--dry-run] [--keep] [--machine-type TYPE] [--client-type TYPE] [--guests "base-kernel linux"] [--seconds SECONDS] [--scheduler PATH] [--bucket NAME] | --sweep
#
# With `gcloud` signed in, and a project and zone set, as for cloud/gcp.sh: build `examples/bench.rs` for our kernel, as a disk image for GCP (`platform-gce`), serving echo on port 7 and HTTP on port 8 (`both 7`), and for Linux, which a Debian instance runs as a program over io_uring, the same server; base-scheduler's echo client, from a checkout beside this one (`--scheduler`); and fetch oha, the HTTP load generator, a release of a known checksum. Upload them to the project's bucket, as cloud/gcp.sh does; make a network of the run's own, whose subnet reaches Google's APIs without external addresses, and a rule admitting its own addresses alone; and start each server, on gVNIC, c3-standard-4 by default (`--machine-type`), and a client, a Debian instance, n2-standard-8 by default (`--client-type`), as a new project allows only 8 of C3's vCPUs a region,, which, from its startup script, measures each server in turn: echo's requests per second and round trips, for 1 and 64 connections of 64 bytes, and for 1 and 8 of 64 KiB, in bulk; and HTTP's, for 64 connections, by oha; each for `--seconds`, 10 by default, after 3 s of warming up. Its results come back through its serial output, which this script reads until it is done, and are printed as a table and kept, with each instance's serial output, in the target directory's `cloud/gcp-bench/NAME.*` (`target/`, unless CARGO_TARGET_DIR moves it). Everything made, but the bucket, is deleted at the end, unless `--keep`; and each instance deletes itself after 30 minutes, whatever becomes of this script. `--sweep` is cloud/gcp.sh's, which finds what any run left, by its names and labels. With `--dry-run`, print the commands that make and delete things, making nothing.
#
# A run of two c3-standard-4 instances and an n2-standard-8 takes about 15 minutes, about US$0.25.
set -euo pipefail
cd "$(dirname "$0")/.."
dry="" keep="" machine=c3-standard-4 client=n2-standard-8 guests="base-kernel linux" seconds=10 bucket="" scheduler="../base-scheduler"
usage="usage: cloud/gcp_bench.sh [--dry-run] [--keep] [--machine-type TYPE] [--client-type TYPE] [--guests \"base-kernel linux\"] [--seconds SECONDS] [--scheduler PATH] [--bucket NAME] | --sweep"
while [ $# -gt 0 ]; do
	case "$1" in
	--dry-run) dry=yes ;;
	--keep) keep=yes ;;
	--sweep) exec cloud/gcp.sh --sweep ;;
	--machine-type | --client-type | --guests | --seconds | --scheduler | --bucket)
		[ $# -ge 2 ] || { echo "$usage" >&2; exit 2; }
		case "$1" in
		--machine-type) machine="$2" ;;
		--client-type) client="$2" ;;
		--guests) guests="$2" ;;
		--seconds) seconds="$2" ;;
		--scheduler) scheduler="$2" ;;
		--bucket) bucket="gs://${2#gs://}" bucket="${bucket%/}" ;;
		esac
		shift
		;;
	*) echo "$usage" >&2; exit 2 ;;
	esac
	shift
done
[ "$seconds" -gt 0 ] 2>/dev/null || { echo "$usage" >&2; exit 2; }
for guest in $guests; do
	case "$guest" in
	base-kernel | linux) ;;
	*) echo "cloud/gcp_bench.sh: no such guest: $guest" >&2; exit 2 ;;
	esac
done
# Each command that makes, uses or deletes something in the project: printed, and run unless dry.
cloud() {
	echo "+ $*" >&2
	[ -n "$dry" ] || "$@"
}
if command -v gcloud >/dev/null; then
	project=$(gcloud config get project 2>/dev/null)
	zone=$(gcloud config get compute/zone 2>/dev/null)
fi
if [ -n "$dry" ]; then
	project=${project:-PROJECT} zone=${zone:-ZONE-a}
fi
if [ -z "${project:-}" ] || [ -z "${zone:-}" ]; then
	echo "cloud/gcp_bench.sh: set a project and zone: gcloud config set project PROJECT; gcloud config set compute/zone ZONE" >&2
	exit 2
fi
region=${zone%-*}
name="base-kernel-test-$(date +%Y%m%d-%H%M%S)"
bucket=${bucket:-"gs://$project-images"}
label=base-kernel-test=true
range=10.128.0.0/20
# oha's release, by its checksum.
oha_url=https://github.com/hatoo/oha/releases/download/v1.17.0/oha-linux-amd64
oha_sha256=85c6eb98066b8c8bd513b2dd96fafd8f9863249ea653606bae1ca2e3a75c43d2

target=$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
[ -n "$target" ] || { echo "cloud/gcp_bench.sh: cargo metadata names no target directory" >&2; exit 1; }
results="$target/cloud/gcp-bench"
directory=$(mktemp -d)
servers=()
for guest in $guests; do
	servers+=("$name-$guest")
done
instances=("${servers[@]}" "$name-client")
made=""

cleanup() {
	# Each instance's serial output, before it goes, within a minute each, and nothing failing here keeps what follows from deleting what was made.
	if [ -z "$dry" ] && [ -n "$made" ]; then
		mkdir -p "$results" || true
		for instance in "${instances[@]}"; do
			timeout 60 gcloud compute instances get-serial-port-output "$instance" --zone="$zone" >"$results/$instance.serial.log" 2>/dev/null || true
		done
		echo "cloud/gcp_bench.sh: serial output in $results/$name-*.serial.log" >&2
	fi
	if [ -z "$keep" ]; then
		for instance in "${instances[@]}"; do
			cloud gcloud compute instances delete "$instance" --zone="$zone" --quiet </dev/null || true
		done
		cloud gcloud compute images delete "$name" --quiet || true
		cloud gcloud compute firewall-rules delete "$name" --quiet || true
		cloud gcloud compute networks subnets delete "$name" --region="$region" --quiet || true
		cloud gcloud compute networks delete "$name" --quiet || true
		cloud gcloud storage rm "$bucket/$name.tar.gz" "$bucket/$name-bench" "$bucket/$name-echo-client" "$bucket/$name-oha" || true
	fi
	rm -rf "$directory"
}
trap cleanup EXIT

# The servers, for our kernel, as a disk image, and for Linux, as a program; the echo client; and oha.
cargo build -q --release --target x86_64-unknown-hermit --no-default-features --features platform-gce --example bench
cargo build -q --release -p base-kernel-boot --target x86_64-unknown-uefi
cargo run -q -p base-kernel-image -- \
	--loader "$target/x86_64-unknown-uefi/release/base-kernel-boot.efi" \
	--kernel "$target/x86_64-unknown-hermit/release/examples/bench" \
	--command-line "-- both 7" --size 1024 --output "$directory/disk.raw"
tar --format=oldgnu -Sczf "$directory/image.tar.gz" -C "$directory" disk.raw
cargo build -q --release --target x86_64-unknown-linux-gnu --example bench
cp "$target/x86_64-unknown-linux-gnu/release/examples/bench" "$directory/bench"
[ -d "$scheduler" ] || { echo "cloud/gcp_bench.sh: no base-scheduler checkout at $scheduler (--scheduler PATH)" >&2; exit 2; }
(cd "$scheduler" && CARGO_TARGET_DIR="$target/base-scheduler" cargo build -q --release --locked -p base-scheduler-benchmark-echo)
cp "$target/base-scheduler/release/base-scheduler-benchmark-echo" "$directory/echo-client"
curl -fsSL -o "$directory/oha" "$oha_url"
echo "$oha_sha256  $directory/oha" | sha256sum -c --quiet - || { echo "cloud/gcp_bench.sh: oha's checksum differs from $oha_sha256" >&2; exit 1; }

[ -z "$dry" ] && gcloud storage buckets describe "$bucket" >/dev/null 2>&1 ||
	cloud gcloud storage buckets create "$bucket" --location="$region" --uniform-bucket-level-access
made=yes
cloud gcloud storage cp "$directory/image.tar.gz" "$bucket/$name.tar.gz"
for tool in bench echo-client oha; do
	cloud gcloud storage cp "$directory/$tool" "$bucket/$name-$tool"
done
cloud gcloud compute images create "$name" --source-uri="$bucket/$name.tar.gz" --guest-os-features=UEFI_COMPATIBLE,GVNIC --labels="$label"
# A network of the run's own: its subnet reaches Google's APIs, for the bucket, without external addresses, and its rule admits its own addresses alone.
cloud gcloud compute networks create "$name" --subnet-mode=custom
cloud gcloud compute networks subnets create "$name" --network="$name" --region="$region" --range="$range" --enable-private-ip-google-access
cloud gcloud compute firewall-rules create "$name" --network="$name" --direction=INGRESS --allow=icmp,tcp:7-8 --source-ranges="$range"
common=(--zone="$zone" --network-interface="nic-type=GVNIC,subnet=$name,no-address" --labels="$label"
	--max-run-duration=30m --instance-termination-action=DELETE)

# Linux's server: the same program, over io_uring, as root, so that it may open as many connections as it is given.
cat >"$directory/linux.sh" <<EOF
#!/bin/bash
gcloud storage cp "$bucket/$name-bench" /usr/local/bin/bench && chmod +x /usr/local/bin/bench
ulimit -n 65536
nohup /usr/local/bin/bench both 7 >/dev/ttyS0 2>&1 &
EOF
addresses=()
for guest in $guests; do
	case "$guest" in
	base-kernel)
		cloud gcloud compute instances create "$name-$guest" "${common[@]}" --machine-type="$machine" --image="$name" --no-shielded-secure-boot
		;;
	linux)
		cloud gcloud compute instances create "$name-$guest" "${common[@]}" --machine-type="$machine" \
			--image-family=debian-13 --image-project=debian-cloud --metadata-from-file=startup-script="$directory/linux.sh"
		;;
	esac
	if [ -n "$dry" ]; then
		addresses+=("$guest=10.128.0.2")
	else
		addresses+=("$guest=$(gcloud compute instances describe "$name-$guest" --zone="$zone" --format='get(networkInterfaces[0].networkIP)')")
	fi
done

# The client: each server in turn, once it answers on both ports, each measurement's result a line of JSON on the serial port, and then a line saying it is done.
cat >"$directory/client.sh" <<EOF
#!/bin/bash
exec >/dev/ttyS0 2>&1
for tool in echo-client oha; do
	gcloud storage cp "$bucket/$name-\$tool" /usr/local/bin/\$tool && chmod +x /usr/local/bin/\$tool
done
ulimit -n 65536
workers=\$(nproc)
seconds=$seconds
result() { echo "bench-result \$1 \$2 \$3 \$4"; }
for server in ${addresses[*]}; do
	guest=\${server%%=*} address=\${server#*=}
	for port in 7 8; do
		for _ in \$(seq 1 300); do
			timeout 1 bash -c "</dev/tcp/\$address/\$port" 2>/dev/null && break
			sleep 1
		done
	done
	echo "bench: measuring \$guest at \$address"
	for case in "1 64" "64 64" "1 65536" "8 65536"; do
		set -- \$case
		output=\$(echo-client client "\$address:7" "\$workers" "\$1" "\$2" 3 "\$seconds" 2>&1 | tail -1)
		result "\$guest" echo "\${1}x\${2}" "\$output"
	done
	oha --no-tui --output-format json -c 64 -z 3s "http://\$address:8/" >/dev/null 2>&1
	output=\$(oha --no-tui --output-format json -c 64 -z "\${seconds}s" "http://\$address:8/" 2>&1 | tr -d '\n')
	result "\$guest" http 64 "\$output"
done
echo bench-done
EOF
cloud gcloud compute instances create "$name-client" "${common[@]}" --machine-type="$client" \
	--image-family=debian-13 --image-project=debian-cloud --metadata-from-file=startup-script="$directory/client.sh"
[ -z "$dry" ] || exit 0

# Its serial output, until it is done, for up to 20 minutes.
serial="$directory/client.serial.log"
for _ in $(seq 1 120); do
	gcloud compute instances get-serial-port-output "$name-client" --zone="$zone" >"$serial" 2>/dev/null || true
	grep -q "^bench-done" "$serial" && break
	sleep 10
done
mkdir -p "$results"
grep -a "^bench-result " "$serial" >"$results/$name.results" || true
grep -q "^bench-done" "$serial" || { echo "cloud/gcp_bench.sh: the client did not finish; its serial output is kept" >&2; exit 1; }
python3 -I - "$results/$name.results" "$results/$name.json" "$machine" "$client" <<'EOF'
import json, sys

rows = []
for line in open(sys.argv[1]):
    _, guest, test, case, output = line.rstrip("\n").split(" ", 4)
    try:
        result = json.loads(output)
    except ValueError:
        rows.append({"guest": guest, "test": test, "case": case, "error": output[:200]})
        continue
    if test == "echo":
        connections, size = (int(part) for part in case.split("x"))
        rate = result["requests_per_second"]
        rows.append({"guest": guest, "test": test, "case": case, "requests_per_second": rate,
                     "p50_us": result["rtt_p50_us"], "p99_us": result["rtt_p99_us"],
                     "megabytes_per_second": rate * size / 1e6})
    else:
        percentiles = result.get("latencyPercentiles", {})
        rows.append({"guest": guest, "test": test, "case": case,
                     "requests_per_second": result["summary"]["requestsPerSec"],
                     "p50_us": (percentiles.get("p50") or 0) * 1e6, "p99_us": (percentiles.get("p99") or 0) * 1e6,
                     "statuses": result.get("statusCodeDistribution", {})})
json.dump({"server": sys.argv[3], "client": sys.argv[4], "rows": rows}, open(sys.argv[2], "w"), indent=2)
print(f"{'guest':12} {'test':5} {'case':10} {'requests/s':>12} {'MB/s':>9} {'p50 µs':>9} {'p99 µs':>9}")
for row in rows:
    if "error" in row:
        print(f"{row['guest']:12} {row['test']:5} {row['case']:10} failed: {row['error']}")
        continue
    megabytes = f"{row['megabytes_per_second']:9.1f}" if "megabytes_per_second" in row else f"{'':9}"
    print(f"{row['guest']:12} {row['test']:5} {row['case']:10} {row['requests_per_second']:12.0f} {megabytes} {row['p50_us']:9.0f} {row['p99_us']:9.0f}")
EOF
echo "cloud/gcp_bench.sh: results in $results/$name.json" >&2
