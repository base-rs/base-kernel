#!/usr/bin/env bash
# Measure our kernel against Linux on Google Compute Engine, from one client in the same zone: cloud/gcp_bench.sh [--dry-run] [--keep] [--machine-type TYPE] [--client-type TYPE] [--order "base-kernel linux base-kernel"] [--seconds SECONDS] [--placement compact|none] [--profile RATE] [--parameters WORDS] [--linux-parameters WORDS] [--baseline PATH] [--offered FILE] [--tests "WORDS"] [--scheduler PATH] [--bucket NAME] | --sweep [--dry-run] [--bucket NAME]
#
# With `gcloud` signed in, and a project and zone set, as for cloud/gcp.sh: build `examples/bench.rs` for our kernel, as a disk image for GCP (`platform-gce`), serving echo on port 7 and HTTP on port 8 (`both 7`), and for Linux, which a Debian instance runs as a program over io_uring, the same server; base-scheduler's echo client, from a checkout beside this one (`--scheduler`); and fetch oha, the HTTP load generator, a release of a known checksum. Upload them to the project's bucket, as cloud/gcp.sh does; make a network of the run's own, whose subnet reaches Google's APIs without external addresses, and a rule admitting its own addresses alone; and start a client, a Debian instance, n2-standard-8 by default (`--client-type`). All are placed near each other, by a compact placement policy of the run's own, unless `--placement none`. Then, for each guest of `--order` in turn, by default our kernel, Linux and our kernel again, so that a drift between the first and the last shows, start a server on gVNIC, c3-standard-4 by default (`--machine-type`), have the client measure it, and delete it: so that one client, on one host, measures every server, within a new project's quotas of 12 vCPUs in all and 8 of C3's a region. The client is told each server in its `bench-server` metadata, and measures, from its startup script: the network's round trip, by 200 pings 10 ms apart, and 100 more 50 ms apart; echo's requests per second and round trips, for every power of two from 1 to 1024 connections of 64 bytes, and for 1 and 8 of 64 KiB, in bulk; and HTTP's, for every power of two from 1 to 1024 connections, by oha, the sweep showing each kernel's rate as concurrency grows, and where it peaks; and, beside each, how many of the server's CPUs were busy through it, by its idle time before and after (`GET /cpu`), and so its CPU time a request, and how many of the client's were, by its own `/proc/stat`, sampled from 1 s into the measurement to 1 s before its end, and left out with `--seconds` under 3, so that a measurement shows which side limited it; each for `--seconds`, 10 by default, after 3 s of warming up. Its results come back through its serial output, a short line each, and are printed as a table and kept, with each instance's serial output, and the client's TCP counters that changed over each echo measurement (`NAME.tcp`), in the target directory's `cloud/gcp-bench/NAME.*` (`target/`, unless CARGO_TARGET_DIR moves it); a measurement that failed fails the run. Everything made, but the bucket, is deleted at the end, unless `--keep`, which keeps the client, the image and the network, though each server goes at its round's end, within the quotas; and each instance deletes itself, whatever becomes of this script: a server after its round's budget and 15 minutes more, and the client after every round's budget, a minute more each, and 10 minutes besides, each round's budget reckoned from the measurements it makes (below). With `--profile RATE`, our kernel is built with its profiler, and line tables, and its servers given the machine's performance counters, which GCE offers on C4 machines and others, not on C3 ones (so `--machine-type c4-standard-4`, say): each of its measurements is profiled, RATE samples a second of each CPU's cycles, from just before its CPUs' first sample to just after their last, its 1,500 most sampled addresses, and the rest's count, said on the client's serial port, and each named with the program's ELF by bench/profile.py into the target directory's `cloud/gcp-bench/NAME-ROUND-TEST-CASE.profile.txt`, beside the raw `.profile`; and Linux's are profiled by `perf`, which Debian gives them through an external address of their own for the run, every CPU, kernel and program alike, RATE samples a second, its flat profile, already named, kept as `NAME-ROUND-TEST-CASE.profile.txt` too. Besides `linux`, Native over io_uring, the order may name two more Linux guests, the same program on the same image: `linux-tokio`, over Tokio's multi-threaded runtime instead (`bench --tokio`), and `linux-tuned`, Native over io_uring on a Linux tuned as one might for a server: its CPU vulnerabilities' mitigations off (`mitigations=off`, besides any `--linux-parameters`, so that it too reboots once) and busy polling on (`net.core.busy_poll` and `busy_read`, 50 µs), of which io_uring's reads, which do not wait in the socket, take only a poll of the device's queue when they find nothing. On an Arm machine type (Axion's c4a and n4a, Ampere's t2a), for the server, the client or both, what runs there is built for aarch64: our kernel as the arm64 Image its loader starts, and the Linux programs, which Debian's arm64 image runs, linked by the linker the environment names (CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER), or else by Zig, through cloud/zig-cc-aarch64-linux-gnu, against glibc 2.36, with rustup's aarch64-unknown-linux-gnu target installed for this checkout's toolchain, and Large System Extensions' atomics and RCpc loads inline in what they compile, as our kernel's are (`-C target-feature=+lse,+rcpc`, unless CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS is set, even empty); oha is its arm64 release; and of them, `--profile` is for c4a alone, whose servers GCE gives performance counters (`--performance-monitoring-unit`), as it does not n4a's or t2a's. As machines of different architectures may not be placed together (an x86 client and an Arm server could not be), measure an Arm server from an Arm client (`--client-type c4a-standard-8`, say), or else with `--placement none`, whose round trips, about 780 µs between them, cap both kernels' requests alike. With `--linux-parameters WORDS`, Linux's servers boot with those kernel parameters too, added to GRUB's command line by their startup script, which reboots them into it once, and says the command line it then has: `nohlt` on aarch64, or `idle=poll` on x86_64, for Linux's idle CPUs to poll rather than halt, say. `--sweep` is cloud/gcp.sh's, which finds what any run left, by its names and labels. With `--dry-run`, print the commands that make and delete things, making nothing.
#
# With `--offered FILE`, each guest is measured again at the rates it offers, the same for every guest, so that their CPU time per request is compared at equal load: echo at the echo client's paced sends (`echo-offered`), and HTTP at oha's rate limit (`http-offered`). FILE is kept beside the run's results, as `NAME.offered`. One oha process cannot offer a high rate: its single rate-limiting task sleeps until each request's release, falls behind, and, with `--latency-correction`, stamps each request's start at its own late wake, so that its lag shows only as a lower rate achieved. So a paced HTTP measurement splits its rate over K oha processes, K being the least of 4, the rate over 100,000 rounded up, and the connections, 3 made 4 (or 2 where the connections or the client's CPUs are fewer than 4), and at most the client's CPUs: each pinned with `taskset` to an even block of its own of the client's CPUs, the last taking any remainder, with as many of oha's worker threads, its share of the connections and of the rate, and all started together. Their rates of successes and their errors are summed, oha's own rate counting its errors as requests, and more errors than connections fail the measurement, as a request cut short at the deadline is one a connection at most; their latencies are the worst process's, each percentile the highest any had, and so a paced HTTP tail is the worst of K, not comparable with a single process's, though fair across guests at a level, as K depends only on the rate, the connections and the client's CPUs. Every paced measurement records the share of its offered rate it achieved (`achieved_ratio`), its requests in flight, its rate achieved times its median latency (`in_flight`), and whether the client fell behind (`client_behind`): short of 98% of the rate while the server's busy CPUs were below 90% of its CPUs and fewer than half the connections had a request in flight, so that most connections sat idle waiting for the client to send, and the shortfall is the client's, not the server's, nor that of a server limited by each connection's latency; and paced HTTP records its oha processes (`oha_processes`), and the least share of its own rate any of them achieved (`min_process_achieved_ratio`). Unpaced HTTP stays a single oha process, unpinned. With `--tests WORDS`, only those tests are measured, of `ping` (both runs of pings), `connect`, `echo`, `http`, `echo-offered` and `http-offered`, all by default: `--tests http-offered --offered FILE`, say, measures HTTP at FILE's rates alone, and each round's budget, and so each instance's lifetime, is reckoned from the measurements it makes.
#
# How long a run takes follows from its rounds' measurements, each about 14 s with the default --seconds, and from each round's server starting, about a minute, and linux-tuned's two more, as it reboots: in December 2026, on c4a, a round of every test and twelve offers took about 9 minutes, and one of --tests http-offered and six offers is expected to take about 2.5.
set -euo pipefail
cd "$(dirname "$0")/.."
dry="" keep="" sweep="" machine=c3-standard-4 client=n2-standard-8 order="base-kernel linux base-kernel" seconds=10 bucket="" scheduler="../base-scheduler" placement=compact profile="" parameters="" linux_parameters="" baseline="" offered_file="" tests="ping connect echo http echo-offered http-offered"
usage="usage: cloud/gcp_bench.sh [--dry-run] [--keep] [--machine-type TYPE] [--client-type TYPE] [--order \"base-kernel linux base-kernel\"] [--seconds SECONDS] [--placement compact|none] [--profile RATE] [--parameters WORDS] [--linux-parameters WORDS] [--baseline PATH] [--offered FILE] [--tests \"WORDS\"] [--scheduler PATH] [--bucket NAME] | --sweep [--dry-run] [--bucket NAME]"
while [ $# -gt 0 ]; do
	case "$1" in
	--dry-run) dry=yes ;;
	--keep) keep=yes ;;
	--sweep) sweep=yes ;;
	--machine-type | --client-type | --order | --seconds | --scheduler | --bucket | --placement | --profile | --parameters | --linux-parameters | --baseline | --offered | --tests)
		[ $# -ge 2 ] || { echo "$usage" >&2; exit 2; }
		case "$1" in
		--machine-type) machine="$2" ;;
		--client-type) client="$2" ;;
		--order) order="$2" ;;
		--seconds) seconds="$2" ;;
		--scheduler) scheduler="$2" ;;
		--placement) placement="$2" ;;
		--profile) profile="$2" ;;
		--parameters) parameters="$2" ;;
		--linux-parameters) linux_parameters="$2" ;;
		--baseline) baseline="$2" ;;
		--offered) offered_file="$2" ;;
		--tests) tests="$2" ;;
		--bucket) bucket="gs://${2#gs://}" bucket="${bucket%/}" ;;
		esac
		shift
		;;
	*) echo "$usage" >&2; exit 2 ;;
	esac
	shift
done
if [ -n "$sweep" ]; then
	exec cloud/gcp.sh --sweep ${dry:+--dry-run} ${bucket:+--bucket "$bucket"}
fi
[ "$seconds" -gt 0 ] 2>/dev/null || { echo "$usage" >&2; exit 2; }
[ -z "$profile" ] || [ "$profile" -gt 0 ] 2>/dev/null || { echo "$usage" >&2; exit 2; }
# Words that GRUB's configuration, a shell script, takes as they are between double quotes.
[[ "$linux_parameters" =~ ^[A-Za-z0-9_.,:=/+\ -]*$ ]] || { echo "cloud/gcp_bench.sh: --linux-parameters takes letters, digits, spaces and _ . , : = / + - alone" >&2; exit 2; }
[ -n "$order" ] || { echo "$usage" >&2; exit 2; }
case "$placement" in
compact | none) ;;
*) echo "$usage" >&2; exit 2 ;;
esac
for guest in $order; do
	case "$guest" in
	base-kernel | linux | linux-tokio | linux-tuned) ;;
	baseline) [ -n "$baseline" ] || { echo "cloud/gcp_bench.sh: the baseline guest needs --baseline PATH" >&2; exit 2; } ;;
	*) echo "cloud/gcp_bench.sh: no such guest: $guest" >&2; exit 2 ;;
	esac
done
[ -z "$baseline" ] || [ -d "$baseline" ] || { echo "cloud/gcp_bench.sh: no checkout of our kernel at $baseline (--baseline PATH)" >&2; exit 2; }
# With --offered FILE, its lines, each TEST CONNECTIONS RATE, TEST http or echo, of 64-byte messages, measured again at that offered rate, as `cargo bake cloud:benchmark:offered` writes them from an earlier run.
offered=""
if [ -n "$offered_file" ]; then
	[ -f "$offered_file" ] || { echo "cloud/gcp_bench.sh: no offered rates at $offered_file (--offered FILE)" >&2; exit 2; }
	# Its lines without carriage returns, the spaces and tabs between their words made one space, and blank lines left out.
	lines=$(tr -d '\r' <"$offered_file" | awk 'NF { $1 = $1; print }')
	[ -n "$lines" ] || { echo "cloud/gcp_bench.sh: $offered_file offers no rate (--offered FILE)" >&2; exit 2; }
	malformed=$(grep -Evx '(http|echo) [1-9][0-9]* [1-9][0-9]*' <<<"$lines" || true)
	[ -z "$malformed" ] || { echo "cloud/gcp_bench.sh: each line of $offered_file says TEST CONNECTIONS RATE, TEST http or echo, and both numbers positive, not: $(head -1 <<<"$malformed") (--offered FILE)" >&2; exit 2; }
	repeated=$(awk 'seen[$1 " " $2]++ { print $1 " " $2; exit }' <<<"$lines")
	[ -z "$repeated" ] || { echo "cloud/gcp_bench.sh: $offered_file offers more than one rate for \`$repeated\`, a test and its connections (--offered FILE)" >&2; exit 2; }
	offered=$(tr '\n' ';' <<<"$lines")
fi
# The tests measured, with --tests, each named once at most: `testing TEST` says whether TEST is one.
[[ "$tests" =~ ^[a-z\ -]*$ ]] || { echo "$usage" >&2; exit 2; }
# Its words, one space between them, by printf, which takes none of them as an option, as echo would `-n` or `-e`.
tests=$(printf '%s ' $tests) tests=${tests% }
for test in $tests; do
	case "$test" in
	-*) echo "cloud/gcp_bench.sh: no test's name starts with -, as $test does (--tests)" >&2; exit 2 ;;
	ping | connect | echo | http | echo-offered | http-offered) ;;
	*) echo "cloud/gcp_bench.sh: no such test: $test, of ping, connect, echo, http, echo-offered and http-offered (--tests)" >&2; exit 2 ;;
	esac
	[ "$(tr ' ' '\n' <<<"$tests" | grep -cx -- "$test")" -eq 1 ] || { echo "cloud/gcp_bench.sh: --tests names $test more than once" >&2; exit 2; }
done
testing() { [[ " $tests " == *" $1 "* ]]; }
# How long a round may take: its unpaced measurements, 13 of echo and 11 of HTTP, and one for each offer of a test measured, each warmed up for 3 s, measured for its seconds and sampled for about 5 s more, and 468 s besides, for a server to start, as linux-tuned's reboot takes, and for its pings and connections; 900 s with the defaults and no offers, and 576 s for --tests http-offered and six offers of HTTP. A server may last as long and 15 minutes more, and the client 10 minutes and a minute more than each round.
measurements=0
! testing echo || measurements=$((measurements + 13))
! testing http || measurements=$((measurements + 11))
for test in echo http; do
	! testing "$test-offered" || measurements=$((measurements + $(tr ';' '\n' <<<"$offered" | grep -c "^$test " || true)))
done
[ "$measurements" -gt 0 ] || testing ping || testing connect ||
	{ echo "cloud/gcp_bench.sh: --tests \"$tests\" measures nothing: echo-offered and http-offered measure only the rates --offered FILE offers them" >&2; exit 2; }
round_seconds=$((468 + measurements * (seconds + 8)))
server_minutes=$((round_seconds / 60 + 15))
[ -d "$scheduler" ] || { echo "cloud/gcp_bench.sh: no base-scheduler checkout at $scheduler (--scheduler PATH)" >&2; exit 2; }
# The server's architecture, aarch64 for Arm's machine types (Axion's C4A and N4A, Ampere's T2A), which both servers are built for: our kernel as a Linux arm64 Image the loader starts, and the Linux program, run by Debian's arm64 image.
arch=x86_64 architecture=X86_64 debian=debian-13
case "$machine" in
c4a-* | n4a-* | t2a-*) arch=aarch64 architecture=ARM64 debian=debian-13-arm64 ;;
esac
# The client's, likewise: on an Arm machine type, its echo client is built for aarch64 too, with the same linker, oha is its arm64 release, and it boots Debian's arm64 image, from Hyperdisk where its machine needs it.
client_arch=x86_64 client_debian=debian-13
case "$client" in
c4a-* | n4a-* | t2a-*) client_arch=aarch64 client_debian=debian-13-arm64 ;;
esac
client_disk=()
case "$client" in
c4-* | c4d-* | c4a-* | n4-* | n4a-*) client_disk=(--boot-disk-type=hyperdisk-balanced) ;;
esac
# A Linux program for aarch64 is linked by the linker cargo is given for aarch64-unknown-linux-gnu, or else by cloud/zig-cc-aarch64-linux-gnu, against a glibc Debian 13's runs, with Zig, which this host's own linker for x86_64 cannot do.
toolchain=""
if [ "$arch" = aarch64 ] || [ "$client_arch" = aarch64 ]; then
	if [ -z "${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER:-}" ]; then
		command -v zig >/dev/null || { echo "cloud/gcp_bench.sh: an Arm machine's Linux programs need a linker for aarch64-unknown-linux-gnu: zig, for cloud/zig-cc-aarch64-linux-gnu, or CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER" >&2; exit 2; }
		export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$PWD/cloud/zig-cc-aarch64-linux-gnu"
	fi
	export CC_aarch64_unknown_linux_gnu="${CC_aarch64_unknown_linux_gnu:-$CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER}"
	# Large System Extensions' atomics and RCpc loads, inline, as our kernel's are, which every Arm machine type GCE has, from Neoverse N1 on: without them, each atomic is a call to a helper that checks for them (`__aarch64_cas8_acq_rel`, say). The standard library's prebuilt code, as its threads' parking, still calls the helpers.
	export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS--C target-feature=+lse,+rcpc}"
	# This checkout's toolchain, which builds them all, base-scheduler's echo client too, as base-scheduler's checkout names none; with aarch64's standard library for Linux.
	toolchain=$(sed -n 's/^channel = "\([^"]*\)".*$/\1/p' rust-toolchain.toml)
	[ -n "$toolchain" ] || { echo "cloud/gcp_bench.sh: no toolchain's channel in rust-toolchain.toml" >&2; exit 2; }
	rustup target list --installed --toolchain "$toolchain" 2>/dev/null | grep -x aarch64-unknown-linux-gnu >/dev/null ||
		{ echo "cloud/gcp_bench.sh: an Arm machine's Linux programs need aarch64's standard library: rustup toolchain install $toolchain --target aarch64-unknown-linux-gnu" >&2; exit 2; }
fi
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
# oha's release, by its checksum; and the newest glibc a Linux program built here may need, Debian 13's.
oha_url=https://github.com/hatoo/oha/releases/download/v1.17.0/oha-linux-amd64
oha_sha256=85c6eb98066b8c8bd513b2dd96fafd8f9863249ea653606bae1ca2e3a75c43d2
if [ "$client_arch" = aarch64 ]; then
	oha_url=https://github.com/hatoo/oha/releases/download/v1.17.0/oha-linux-arm64
	oha_sha256=0b360c858f6277a5fca691d38adbd2dbc8c344d049ddf1a12fee8a762351ea24
fi
glibc=2.41

target=$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
[ -n "$target" ] || { echo "cloud/gcp_bench.sh: cargo metadata names no target directory" >&2; exit 1; }
results="$target/cloud/gcp-bench"
directory=$(mktemp -d)
instances=()
made=""

cleanup() {
	# Each instance's serial output, before it goes, within a minute each, and nothing failing here keeps what follows from deleting what was made.
	if [ -z "$dry" ] && [ -n "$made" ]; then
		mkdir -p "$results" || true
		# The client's, and a server's whose round did not finish, which is not yet kept.
		for instance in "${instances[@]}"; do
			[ -s "$results/$instance.serial.log" ] ||
				timeout 60 gcloud compute instances get-serial-port-output "$instance" --zone="$zone" >"$results/$instance.serial.log" 2>/dev/null || true
		done
		echo "cloud/gcp_bench.sh: serial output in $results/$name-*.serial.log" >&2
	fi
	if [ -z "$keep" ] && { [ -n "$made" ] || [ -n "$dry" ]; }; then
		for instance in "${instances[@]}"; do
			cloud gcloud compute instances delete "$instance" --zone="$zone" --quiet </dev/null 2>/dev/null || true
		done
		cloud gcloud compute images delete "$name" --quiet || true
		[ -z "$baseline" ] || cloud gcloud compute images delete "$name-baseline" --quiet || true
		cloud gcloud compute firewall-rules delete "$name" --quiet || true
		[ "$placement" = none ] || cloud gcloud compute resource-policies delete "$name" --region="$region" --quiet || true
		cloud gcloud compute networks subnets delete "$name" --region="$region" --quiet || true
		cloud gcloud compute networks delete "$name" --quiet || true
		cloud gcloud storage rm --continue-on-error "$bucket/$name.tar.gz" "$bucket/$name-bench" "$bucket/$name-echo-client" "$bucket/$name-oha" ${baseline:+"$bucket/$name-baseline.tar.gz"} || true
	fi
	rm -rf "$directory"
}
trap cleanup EXIT

# The servers, for our kernel, as a disk image, and for Linux, as a program; the echo client; and oha. With `--baseline PATH`, our kernel from that checkout too, as a second image, the `baseline` guest, which the same client measures, between rounds of this checkout's, so that the two are compared on one client and placement, which differ more from run to run than a small change does. PATH, as `--scheduler`'s, is from this checkout's root; its kernel is packaged with this checkout's loader, which a baseline from before a change to how the two meet would not boot with. With `--parameters WORDS`, this checkout's kernel boots with those kernel parameters, such as `interrupt-intervals=0,0`, and the baseline's without: so that the same code may be measured against itself, configured otherwise.
# With the profiler, line tables too, which name the samples' functions, inlined ones included, and change no code; and frame pointers, which give the samples their callers, at a little cost, in a target directory of their own, as the flags differ: added to the target's flags in .cargo/config.toml, which cargo keeps.
# Build the bench from the checkout at $1, in target directory $2, to the ELF $3.
build_kernel() {
	if [ -n "$profile" ]; then
		(cd "$1" && env CARGO_TARGET_DIR="$2/frame-pointers" CARGO_PROFILE_RELEASE_DEBUG=line-tables-only \
			"CARGO_TARGET_$(tr a-z A-Z <<<"$arch")_UNKNOWN_HERMIT_RUSTFLAGS=-C force-frame-pointers=yes" \
			cargo build -q --release --target "$arch-unknown-hermit" --no-default-features --features platform-gce,profiler --example bench)
		cp "$2/frame-pointers/$arch-unknown-hermit/release/examples/bench" "$3"
	else
		(cd "$1" && CARGO_TARGET_DIR="$2" cargo build -q --release --target "$arch-unknown-hermit" --no-default-features --features platform-gce --example bench)
		cp "$2/$arch-unknown-hermit/release/examples/bench" "$3"
	fi
	# On aarch64, flattened too, beside the ELF, which names its addresses, as crates/system/run.sh flattens it, with BASE_KERNEL_OBJCOPY, or `llvm-objcopy`, or the toolchain's.
	if [ "$arch" = aarch64 ]; then
		"$(llvm_tool objcopy BASE_KERNEL_OBJCOPY)" -O binary "$3" "${3%.elf}.image"
	fi
}
# An LLVM tool, `llvm-$1`: the one variable $2 names, or the PATH's, or the toolchain's, from rustup's `llvm-tools`.
llvm_tool() {
	local named="${!2:-}"
	echo "${named:-$(command -v "llvm-$1" || echo "$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-$1")}"
}
cargo build -q --release -p base-kernel-boot --target "$arch-unknown-uefi"
# The image of the ELF $1, or on aarch64 of its flat Image beside it, as the archive $2, with the kernel parameters $3 before the program's arguments.
build_image() {
	cargo run -q -p base-kernel-image -- \
		--loader "$target/$arch-unknown-uefi/release/base-kernel-boot.efi" \
		--kernel "$([ "$arch" = x86_64 ] && echo "$1" || echo "${1%.elf}.image")" \
		--command-line "${3:+$3 }-- both 7" --size 1024 --output "$directory/disk.raw"
	tar --format=oldgnu -Sczf "$2" -C "$directory" disk.raw
	rm "$directory/disk.raw"
}
build_kernel . "$target" "$directory/bench.elf"
build_image "$directory/bench.elf" "$directory/image.tar.gz" "$parameters"
if [ -n "$baseline" ]; then
	build_kernel "$baseline" "$target/baseline" "$directory/baseline.elf"
	build_image "$directory/baseline.elf" "$directory/baseline.tar.gz"
fi
# With its symbols, which Zig's linker would otherwise strip with the debug information, so that perf names the program's functions.
CARGO_PROFILE_RELEASE_STRIP=none cargo build -q --release --target "$arch-unknown-linux-gnu" --example bench
cp "$target/$arch-unknown-linux-gnu/release/examples/bench" "$directory/bench"
# For an aarch64 client, with this checkout's toolchain, as found above; for x86_64's, with the one base-scheduler's checkout builds with, as before.
client_toolchain=""
[ "$client_arch" = x86_64 ] || client_toolchain=$toolchain
(cd "$scheduler" && env ${client_toolchain:+RUSTUP_TOOLCHAIN=$client_toolchain} CARGO_TARGET_DIR="$target/base-scheduler" cargo build -q --release --locked --target "$client_arch-unknown-linux-gnu" -p base-scheduler-benchmark-echo)
cp "$target/base-scheduler/$client_arch-unknown-linux-gnu/release/base-scheduler-benchmark-echo" "$directory/echo-client"
# Built against this host's glibc, or Zig's 2.36 for aarch64, the Linux programs must need no newer one than Debian's.
for program in bench echo-client; do
	# The host's objdump for an x86_64 program; LLVM's, which reads any, for an aarch64 one.
	program_arch=$arch
	[ "$program" = bench ] || program_arch=$client_arch
	dump=objdump
	[ "$program_arch" = x86_64 ] || dump=$(llvm_tool objdump BASE_KERNEL_OBJDUMP)
	needed=$("$dump" -T "$directory/$program" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | sort -V | tail -1)
	[ "$(printf '%s\n%s\n' "$needed" "$glibc" | sort -V | tail -1)" = "$glibc" ] ||
		{ echo "cloud/gcp_bench.sh: $program needs glibc $needed, newer than Debian 13's $glibc" >&2; exit 1; }
done
curl -fsSL -o "$directory/oha" "$oha_url"
echo "$oha_sha256  $directory/oha" | sha256sum -c --quiet - || { echo "cloud/gcp_bench.sh: oha's checksum differs from $oha_sha256" >&2; exit 1; }

[ -z "$dry" ] && gcloud storage buckets describe "$bucket" >/dev/null 2>&1 ||
	cloud gcloud storage buckets create "$bucket" --location="$region" --uniform-bucket-level-access
made=yes
cloud gcloud storage cp "$directory/image.tar.gz" "$bucket/$name.tar.gz"
for tool in bench echo-client oha; do
	cloud gcloud storage cp "$directory/$tool" "$bucket/$name-$tool"
done
cloud gcloud compute images create "$name" --source-uri="$bucket/$name.tar.gz" --guest-os-features=UEFI_COMPATIBLE,GVNIC --architecture="$architecture" --labels="$label"
if [ -n "$baseline" ]; then
	cloud gcloud storage cp "$directory/baseline.tar.gz" "$bucket/$name-baseline.tar.gz"
	cloud gcloud compute images create "$name-baseline" --source-uri="$bucket/$name-baseline.tar.gz" --guest-os-features=UEFI_COMPATIBLE,GVNIC --architecture="$architecture" --labels="$label"
fi
# A network of the run's own: its subnet reaches Google's APIs, for the bucket, without external addresses, and its rule admits its own addresses alone.
cloud gcloud compute networks create "$name" --subnet-mode=custom
cloud gcloud compute networks subnets create "$name" --network="$name" --region="$region" --range="$range" --enable-private-ip-google-access
cloud gcloud compute firewall-rules create "$name" --network="$name" --direction=INGRESS --allow=icmp,tcp:7-8 --source-ranges="$range"
common=(--zone="$zone" --network-interface="nic-type=GVNIC,subnet=$name,no-address" --labels="$label"
	--max-run-duration=${server_minutes}m --instance-termination-action=DELETE)
# A compact placement policy, unless `--placement none`, so that the client and each server are near each other, and their round trips, which decide a lone connection's figures, alike from round to round.
if [ "$placement" = compact ]; then
	cloud gcloud compute resource-policies create group-placement "$name" --collocation=collocated --region="$region"
	common+=(--resource-policies="$name" --maintenance-policy=TERMINATE)
fi

# C4 machines boot from Hyperdisk alone, of 4 GB at least, which our kernel's image, of 1 GB, is grown to; Debian's is larger.
disk=() small=()
case "$machine" in
c4-* | c4d-* | c4a-* | n4-* | n4a-*) disk=(--boot-disk-type=hyperdisk-balanced) small=(--boot-disk-size=4GB) ;;
esac

# The client: each server its metadata names in turn, once it answers on both ports, each measurement's result a short line on the serial port, and a line when the round is done.
cat >"$directory/client.sh" <<EOF
#!/bin/bash
# The first serial port: x86_64's 16550, or an Arm machine's PL011; without its login prompt, whose getty, starting once this script has, as on Debian's arm64 image, would hang the port up under it, and what follows be lost.
serial=/dev/ttyS0
[ -c /dev/ttyAMA0 ] && serial=/dev/ttyAMA0
systemctl mask --now "serial-getty@\${serial#/dev/}.service" >/dev/null 2>&1
exec >"\$serial" 2>&1
for tool in echo-client oha; do
	gcloud storage cp "$bucket/$name-\$tool" /usr/local/bin/\$tool && chmod +x /usr/local/bin/\$tool
done
ulimit -n 65536
workers=\$(nproc)
seconds=$seconds
offered="$offered"
# The tests measured (--tests): \`testing TEST\` says whether TEST is one.
tests="$tests"
testing() { [[ " \$tests " == *" \$1 "* ]]; }
metadata=http://metadata.google.internal/computeMetadata/v1/instance/attributes/bench-server
# How long the server's CPUs have been idle, from its HTTP port, before and after each measurement, so that its busy CPUs through it are known.
cpu() { curl -fs --max-time 5 "http://\$1:8/cpu" || echo '{}'; }
# The client's own, as the server's are said, from its /proc/stat: sampled 1 s into a measurement and 1 s before its end, in the background, so that the client's starting, connecting and summing up, which leave CPUs idle, are outside it; so that a measurement shows whether the client, rather than the server, was the limit.
client_cpu() { python3 -c "import os, time; ticks = os.sysconf('SC_CLK_TCK'); lines = open('/proc/stat').read().splitlines(); f = lines[0].split(); print('{\\"cpus\\": %d, \\"now_ns\\": %d, \\"idle_ns\\": %d}' % (sum(1 for l in lines if l.startswith('cpu') and l[3].isdigit()), time.clock_gettime_ns(time.CLOCK_MONOTONIC), (int(f[4]) + int(f[5])) * 10**9 // ticks))"; }
client_sample() {
	rm -f /tmp/client-before /tmp/client-after
	client_sampler=""
	[ "\$seconds" -ge 3 ] || return 0
	( sleep 1; client_cpu >/tmp/client-before; sleep \$((seconds - 2)); client_cpu >/tmp/client-after ) &
	client_sampler=\$!
}
client_sampled() {
	[ -z "\$client_sampler" ] || wait "\$client_sampler" || true
	client_before=\$(cat /tmp/client-before 2>/dev/null || true) client_after=\$(cat /tmp/client-after 2>/dev/null || true)
	# A sample that was due and failed, or was cut short, said as such, rather than left out as when none was due.
	if [ -n "\$client_sampler" ]; then
		[[ "\$client_before" == '{'*'}' ]] || client_before=missing
		[[ "\$client_after" == '{'*'}' ]] || client_after=missing
	fi
}
# With --profile, each server's measurements profiled: begun before the CPUs' first sample, and ended after their last; our kernel's most sampled addresses said, each on a line of its own, and the rest's count, and Linux's flat profile from perf's report, each line said.
profile_rate=$profile
profile_start() {
	[ -n "\$profile_rate" ] || return 0
	curl -fs --max-time 5 "http://\$1:8/profile/start?rate=\$profile_rate" >/dev/null || echo "bench: the profile of \$3 could not start"
}
profile_stop() {
	[ -n "\$profile_rate" ] || return 0
	curl -fs --max-time 30 "http://\$1:8/profile/stop" >/tmp/profile.txt || { echo "bench: the profile of \$4 could not end"; return 0; }
	awk -v prefix="bench-profile \$3 \$4" '!/^0x/ { print prefix, \$0; next } ++listed <= 1500 { print prefix, \$0; next } { others += \$2 } END { if (listed) print prefix, "others", others + 0 }' /tmp/profile.txt
}
# Every TCP counter of the client's that changed over a measurement, as Linux's nstat says them, on a line of their own: among them, the segments each side sent, and those the client sent again, or took from the server out of order or twice, as a sign of losses either way.
tcp_counters() {
	echo "bench-tcp \$1 \$2 \$3 \$4 \$(nstat 2>/dev/null | awk '/^Tcp/ && \$2 != 0 { printf "%s=%s ", \$1, \$2 }')"
}
# Each result, its fields alone, on a line of its own, of at most 1000 characters, as a paced HTTP measurement's run past 400: \`result ROUND GUEST TEST CASE PROGRAM [ARGUMENTS...]\`, the fields what the Python program prints, given the arguments.
result() {
	local fields given="\${*:6}"
	fields=\$(python3 -c "\$5" "\${@:6}" 2>&1) || fields="failed: \$(tail -1 <<<"\$fields") \${given:0:100}"
	echo "bench-result \$1 \$2 \$3 \$4 \$(tr -d '\n' <<<"\${fields:0:1000}")"
}
# A measurement's fields, which \`result\` takes as the program "\$measured_fields", given KIND, the CONNECTIONS, and what it is given: \`echo CONNECTIONS OUTPUT BEFORE AFTER CLIENT_BEFORE CLIENT_AFTER\`, the echo client's report; or \`http CONNECTIONS RATE PROCESSES BEFORE AFTER CLIENT_BEFORE CLIENT_AFTER\`, from oha's processes' reports, as \`ohas\` leaves them, RATE empty if unpaced. Its rate and latencies; the server's busy and stolen CPUs, from its idle time before and after, and so its CPU time a request; the client's busy CPUs, sampled within the measurement; and, paced, its offered rate, the share of it achieved, its requests in flight, by Little's law its rate achieved times its median latency, and whether the client fell behind: short of 98% of the rate while the server's busy CPUs were below 90% of its CPUs and fewer than half the connections had a request in flight, so that most connections sat idle, waiting for the client to send, and the shortfall is the client's, not the server's, nor that of a server limited by each connection's latency, every connection busy.
cat >/tmp/fields.py <<'FIELDS'
import json, sys

def sampled(before, after):
    if before.startswith('{') and after.startswith('{'):
        pair = [json.loads(before), json.loads(after)]
        return {'client_cpus': pair[1]['cpus'], 'client_busy_cpus': pair[1]['cpus'] - (pair[1]['idle_ns'] - pair[0]['idle_ns']) / (pair[1]['now_ns'] - pair[0]['now_ns'])}
    return {'client_sampled': False} if before or after else {}

def server(before, after, rate):
    c = [json.loads(before), json.loads(after)]
    wall = c[1]['now_ns'] - c[0]['now_ns']
    busy = c[0]['cpus'] - (c[1]['idle_ns'] - c[0]['idle_ns']) / wall
    return {'server_cpus': c[0]['cpus'], 'busy_cpus': busy, 'stolen_cpus': (c[1]['steal_ns'] - c[0]['steal_ns']) / wall, 'cpu_us': busy * 1e6 / rate}

def paced(fields, connections):
    if fields.get('offered_requests_per_second'):
        fields['achieved_ratio'] = fields['requests_per_second'] / fields['offered_requests_per_second']
        fields['in_flight'] = fields['requests_per_second'] * fields['p50_us'] / 1e6
        fields['client_behind'] = fields['achieved_ratio'] < 0.98 and fields['busy_cpus'] < 0.9 * fields['server_cpus'] and fields['in_flight'] < connections / 2

def echo(output):
    r = json.loads(output)
    fields = {'requests_per_second': r['requests_per_second'], 'p50_us': r['rtt_p50_us'], 'p99_us': r['rtt_p99_us']}
    if r.get('offered_requests_per_second'):
        fields.update(offered_requests_per_second=r['offered_requests_per_second'], send_delay_p99_us=r['paced_send_delay_p99_us'])
    return fields

def oha(index):
    r = json.load(open('/tmp/oha-%d.json' % index))
    statuses = r.get('statusCodeDistribution', {})
    assert set(statuses) == {'200'}, statuses
    p = r['latencyPercentiles']
    errors = sum(r.get('errorDistribution', {}).values())
    # oha's rate counts its errors as requests: its successes' alone.
    return {'requests_per_second': r['summary']['requestsPerSec'] - errors / r['summary']['total'], 'p50_us': p['p50'] * 1e6, 'p99_us': p['p99'] * 1e6, 'errors': errors}

# oha's processes, /tmp/oha-0.json and on, over CONNECTIONS, each offered /tmp/oha-INDEX.rate if paced: their rates of successes and their errors summed, more errors than connections failing the measurement, as a request cut short at the deadline is one a connection at most, and their latencies the worst process's, each percentile the highest any process had, as their reports cannot give the percentiles of all their requests together; and, paced, how many there were, and the least share of its own offered rate any of them achieved.
def http(connections, rate, processes):
    parts = [oha(index) for index in range(int(processes))]
    fields = {key: sum(part[key] for part in parts) for key in ('requests_per_second', 'errors')}
    assert fields['errors'] <= connections, 'oha had %d errors over %d connections' % (fields['errors'], connections)
    fields.update({key: max(part[key] for part in parts) for key in ('p50_us', 'p99_us')})
    if rate:
        fields.update(offered_requests_per_second=float(rate), oha_processes=len(parts))
        fields['min_process_achieved_ratio'] = min(part['requests_per_second'] / float(open('/tmp/oha-%d.rate' % index).read()) for index, part in enumerate(parts))
    return fields

def main(kind, connections, *given):
    connections = int(connections)
    fields = echo(given[0]) if kind == 'echo' else http(connections, given[0], given[1])
    given = given[1:] if kind == 'echo' else given[2:]
    fields.update(server(given[0], given[1], fields['requests_per_second']))
    fields.update(sampled(given[2], given[3]))
    paced(fields, connections)
    print(json.dumps(fields))

main(*sys.argv[1:])
FIELDS
measured_fields="exec(open('/tmp/fields.py').read())"
# A measurement of echo, TEST CONNECTIONS BYTES [RATE], unpaced, or at RATE requests a second offered across the connections. Warmed up first, and then measured alone, so that the warming up is outside the CPUs' sample, as for HTTP; the measuring client's own starting and connecting are in it, a little of it, for either kernel.
measure_echo() {
	local test=\$1 connections=\$2 bytes=\$3 rate=\${4:-}
	echo-client client "\$address:7" "\$workers" "\$connections" "\$bytes" 0 3 \$rate >/dev/null 2>&1
	profile_start "\$address" "\$guest" "\$test \${connections}x\${bytes}"
	nstat -n 2>/dev/null || true
	before=\$(cpu "\$address")
	client_sample
	output=\$(echo-client client "\$address:7" "\$workers" "\$connections" "\$bytes" 0 "\$seconds" \$rate 2>&1 | tail -1)
	after=\$(cpu "\$address")
	client_sampled
	profile_stop "\$address" "\$guest" "\$round" "\$test-\${connections}x\${bytes}"
	tcp_counters "\$round" "\$guest" "\$test" "\${connections}x\${bytes}"
	result "\$round" "\$guest" "\$test" "\${connections}x\${bytes}" "\$measured_fields" echo "\$connections" "\$output" "\$before" "\$after" "\$client_before" "\$client_after"
}
# HTTP from oha, \`ohas CONNECTIONS RATE DURATION\`, each process's report in /tmp/oha-INDEX.json and, paced, its own rate in /tmp/oha-INDEX.rate; how many processes on its output. Unpaced, one process, unpinned. At RATE requests a second, as one process's rate-limiting task falls behind at high rates, sleeping until each request's release, and with --latency-correction stamps each request's start at its own late wake, so that its lag shows only as a lower rate achieved: ceil(RATE / 100000) processes, at most 4 and the connections, 3 made 4 (or 2 where the connections or the client's CPUs are fewer than 4), so that the CPUs divide evenly, and at most the client's CPUs; each with its share of the connections and of the rate, all started together, each pinned with taskset to an even block of its own of the client's CPUs, the last taking any remainder, with as many of oha's worker threads.
ohas() {
	local connections=\$1 rate=\$2 duration=\$3 cpus processes share index start end connections_share rate_share pids=()
	rm -f /tmp/oha-*.json /tmp/oha-*.rate
	if [ -z "\$rate" ]; then
		oha --no-tui --output-format json -c "\$connections" -z "\$duration" "http://\$address:8/" >/tmp/oha-0.json 2>&1
		echo 1
		return
	fi
	cpus=\$(nproc)
	processes=\$(((rate + 99999) / 100000))
	[ "\$processes" -le 4 ] || processes=4
	[ "\$processes" -le "\$connections" ] || processes=\$connections
	if [ "\$processes" -eq 3 ]; then
		processes=2
		[ "\$connections" -lt 4 ] || [ "\$cpus" -lt 4 ] || processes=4
	fi
	[ "\$processes" -le "\$cpus" ] || processes=\$cpus
	share=\$((cpus / processes))
	for ((index = 0; index < processes; index++)); do
		start=\$((index * share)) end=\$(((index + 1) * share - 1))
		[ "\$index" -lt \$((processes - 1)) ] || end=\$((cpus - 1))
		connections_share=\$((connections / processes + (index < connections % processes ? 1 : 0)))
		rate_share=\$((rate / processes + (index < rate % processes ? 1 : 0)))
		echo "\$rate_share" >/tmp/oha-\$index.rate
		taskset -c "\$start-\$end" oha --no-tui --output-format json --worker-threads \$((end - start + 1)) -c "\$connections_share" -q "\$rate_share" --latency-correction -z "\$duration" "http://\$address:8/" >/tmp/oha-\$index.json 2>&1 &
		pids+=(\$!)
	done
	wait "\${pids[@]}"
	echo "\$processes"
}
# A measurement of HTTP, TEST CONNECTIONS [RATE], unpaced, or at RATE requests a second, which oha's processes offer across the connections, as \`ohas\` says, its latencies corrected to start when each process's rate limiter releases each request, which leaves out the limiter's own lateness, unlike the echo client's, which start at each request's scheduled send. Warmed up first, likewise, by the same processes.
measure_http() {
	local test=\$1 connections=\$2 rate=\${3:-} processes
	ohas "\$connections" "\$rate" 3s >/dev/null
	profile_start "\$address" "\$guest" "\$test \$connections"
	before=\$(cpu "\$address")
	client_sample
	processes=\$(ohas "\$connections" "\$rate" "\${seconds}s")
	after=\$(cpu "\$address")
	client_sampled
	profile_stop "\$address" "\$guest" "\$round" "\$test-\$connections"
	result "\$round" "\$guest" "\$test" "\$connections" "\$measured_fields" http "\$connections" "\$rate" "\$processes" "\$before" "\$after" "\$client_before" "\$client_after"
}
measured=""
echo bench-client-ready
while true; do
	server=\$(curl -fs -H Metadata-Flavor:Google "\$metadata" || true)
	[ "\$server" = end ] && break
	read -r round guest address <<<"\$server"
	if [ -z "\$round" ] || [ "\$round" = "\$measured" ]; then
		sleep 2
		continue
	fi
	for port in 7 8; do
		for _ in \$(seq 1 300); do
			timeout 1 bash -c "</dev/tcp/\$address/\$port" 2>/dev/null && break
			sleep 1
		done
	done
	echo "bench: round \$round, measuring \$guest at \$address"
	if testing ping; then
		ping -c 200 -i 0.01 "\$address" >/tmp/ping.txt 2>&1
		result "\$round" "\$guest" ping 200 "import json, re; times = sorted(float(t) * 1000 for t in re.findall(r'time=([0-9.]+) ms', open('/tmp/ping.txt').read())); assert len(times) > 100, times; pings = [(float(t) * 1000, int(n)) for n, t in re.findall(r'icmp_seq=([0-9]+) .*time=([0-9.]+) ms', open('/tmp/ping.txt').read())]; print(json.dumps({'p50_us': round(times[len(times) // 2]), 'p99_us': round(times[len(times) * 99 // 100]), 'slowest': [[n, round(t)] for t, n in sorted(pings, reverse=True)[:3]]}))"
		# And 100 more, 50 ms apart, the flow set up by then: so that a reply held until something else wakes its CPU shows, as a delay that grows with the time between pings, its slowest the p99.
		ping -c 100 -i 0.05 "\$address" >/tmp/ping.txt 2>&1
		result "\$round" "\$guest" ping 100x50ms "import json, re; times = sorted(float(t) * 1000 for t in re.findall(r'time=([0-9.]+) ms', open('/tmp/ping.txt').read())); assert len(times) > 50, times; pings = [(float(t) * 1000, int(n)) for n, t in re.findall(r'icmp_seq=([0-9]+) .*time=([0-9.]+) ms', open('/tmp/ping.txt').read())]; print(json.dumps({'p50_us': round(times[len(times) // 2]), 'p99_us': round(times[len(times) * 99 // 100]), 'slowest': [[n, round(t)] for t, n in sorted(pings, reverse=True)[:3]]}))"
	fi
	if testing connect; then
		# 100 new connections to the echo port, one at a time, 10 ms apart, each timed until it is established: each is a new flow to the network, as each first ping is, so that what a flow's first packet costs shows.
		result "\$round" "\$guest" connect 100 "$(printf '%b' "import json, socket, sys, time\ntimes = []\nfor _ in range(100):\n    connection = socket.socket(); connection.settimeout(5); start = time.perf_counter(); connection.connect((sys.argv[1], 7)); times.append((time.perf_counter() - start) * 1e6); connection.close(); time.sleep(0.01)\norder = sorted(times)\nprint(json.dumps({'p50_us': round(order[50]), 'p99_us': round(order[99]), 'slowest': [[n + 1, round(t)] for t, n in sorted(((t, n) for n, t in enumerate(times)), reverse=True)[:3]]}))")" "\$address"
	fi
	if testing echo; then
		for case in "1 64" "2 64" "4 64" "8 64" "16 64" "32 64" "64 64" "128 64" "256 64" "512 64" "1024 64" "1 65536" "8 65536"; do
			set -- \$case
			measure_echo echo "\$1" "\$2"
		done
	fi
	if testing http; then
		for connections in 1 2 4 8 16 32 64 128 256 512 1024; do
			measure_http http "\$connections"
		done
	fi
	# With --offered, each of its numbers of connections again at its offered rate, for each offered test measured, the same for every guest, so that each serves the same load at the same concurrency, and their CPU time per request is compared at equal load; their latency is from each request's scheduled send for echo, and from its release by oha's rate limiter for HTTP.
	IFS=';' read -ra offers <<<"\$offered"
	for offer in "\${offers[@]}"; do
		set -- \$offer
		case "\$1" in
		echo) ! testing echo-offered || measure_echo echo-offered "\$2" 64 "\$3" ;;
		http) ! testing http-offered || measure_http http-offered "\$2" "\$3" ;;
		esac
	done
	echo "bench-round-done \$round"
	measured=\$round
done
EOF
# Linux's server: the same program, over io_uring or, for linux-tokio, Tokio, as root, so that it may open as many connections as it is given.
linux_words=$(printf %q "$linux_parameters")
cat >"$directory/linux.sh" <<EOF
#!/bin/bash
# Which Linux guest this is, from its instance's metadata: linux, linux-tokio or linux-tuned.
variant=\$(curl -fs --retry 5 --retry-all-errors -H 'Metadata-Flavor: Google' http://metadata.google.internal/computeMetadata/v1/instance/attributes/bench-variant)
echo "bench-linux: guest \$variant"
# Without it, nothing serves, so that the round fails rather than measure another guest under its name.
case "\$variant" in
linux | linux-tokio | linux-tuned) ;;
*) echo "bench-linux: no guest given, so nothing serves"; exit 1 ;;
esac
# Linux's own kernel parameters, from --linux-parameters, and, tuned, with its mitigations off: added to GRUB's command line, and the instance rebooted into them, once; and the command line said, so that it shows whether they were taken.
words=$linux_words
[ "\$variant" != linux-tuned ] || words="\${words:+\$words }mitigations=off"
if [ -n "\$words" ] && [ ! -e /var/lib/bench-linux-parameters ]; then
	touch /var/lib/bench-linux-parameters
	printf 'GRUB_CMDLINE_LINUX_DEFAULT="\$GRUB_CMDLINE_LINUX_DEFAULT %s"\n' "\$words" >/etc/default/grub.d/99-bench.cfg
	update-grub >/dev/null 2>&1 && exec systemctl reboot
	# Without them, nothing serves, so that the round fails rather than measure Linux without its parameters.
	echo "bench-linux: GRUB could not be updated for \$words, so nothing serves"
	exit 1
fi
echo "bench-linux: kernel command line \$(cat /proc/cmdline)"
# The mitigations of the CPU's vulnerabilities Linux runs with, which its system calls and interrupts pay for: each said.
for vulnerability in /sys/devices/system/cpu/vulnerabilities/*; do
	echo "bench-linux: vulnerability \${vulnerability##*/}: \$(cat "\$vulnerability")"
done
# With --profile, Linux's profiler, perf, from Debian, which this instance's external address reaches, and every symbol of the kernel's to be named.
if [ -n "$profile" ]; then
	# Debian's package lists, which apt-daily may be refreshing at first boot, under a lock that apt-get update does not wait for: tried for up to 5 minutes; then perf, waiting for dpkg's locks.
	timeout 300 sh -c 'until apt-get -q update >/dev/null 2>&1; do sleep 5; done'
	DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=300 install -y -q linux-perf >/dev/null 2>&1 || echo "bench-linux: perf could not be installed"
	sysctl -q kernel.kptr_restrict=0 kernel.perf_event_paranoid=-1
	echo "bench-linux: \$(perf version 2>&1)"
fi
gcloud storage cp "$bucket/$name-bench" /usr/local/bin/bench && chmod +x /usr/local/bin/bench
ulimit -n 65536
# How Linux idles, which its idle time counts: whether it polls before halting. Said to the script's output, which GCE's runner puts on the serial port, as it does not what is written to the port itself.
echo "bench-linux: cpuidle driver \$(cat /sys/devices/system/cpu/cpuidle/current_driver 2>/dev/null), governor \$(cat /sys/devices/system/cpu/cpuidle/current_governor 2>/dev/null)"
# The first serial port: x86_64's 16550, or an Arm machine's PL011, without its login prompt, as the client's.
serial=/dev/ttyS0
[ -c /dev/ttyAMA0 ] && serial=/dev/ttyAMA0
systemctl mask --now "serial-getty@\${serial#/dev/}.service" >/dev/null 2>&1
# Tuned, busy polling on, as one might for a server: poll and epoll would spin on the device's queue for up to 50 µs before they wait, but io_uring's reads, which do not wait in the socket, take only one poll of it when they find nothing.
[ "\$variant" != linux-tuned ] || sysctl -q net.core.busy_poll=50 net.core.busy_read=50
scheduler=""
[ "\$variant" != linux-tokio ] || scheduler=--tokio
# Said to the script's output, as the server's own is not: which scheduler serves.
echo "bench-linux: serving with bench \${scheduler:+\$scheduler }both 7"
nohup /usr/local/bin/bench \$scheduler both 7 >"\$serial" 2>&1 &
EOF
# The client lasts the run: 10 minutes, and each round's longest.
rounds=$(wc -w <<<"$order")
instances+=("$name-client")
cloud gcloud compute instances create "$name-client" "${common[@]/--max-run-duration=${server_minutes}m/--max-run-duration=$((10 + rounds * (round_seconds / 60 + 1)))m}" --machine-type="$client" \
	"${client_disk[@]}" --image-family="$client_debian" --image-project=debian-cloud --metadata-from-file=startup-script="$directory/client.sh"

# Read the client's serial output, until `pattern` appears in it, for up to `seconds`: `wait_for PATTERN SECONDS`. Read on from where the last read ended, as gcloud says, and kept whole here, since GCE keeps only the last megabyte, which profiles may outgrow.
serial="$directory/client.serial.log"
: >"$serial"
offset=0
wait_for() {
	local deadline=$((SECONDS + $2)) next
	while [ "$SECONDS" -lt "$deadline" ]; do
		# As JSON, its contents exactly and where they end, since gcloud's text ends each read with a newline of its own, which would split a line a read ended within.
		if gcloud compute instances get-serial-port-output "$name-client" --zone="$zone" --start="$offset" --format=json >"$directory/serial.json" 2>/dev/null &&
			next=$(python3 -I -c 'import json, sys; read = json.load(open(sys.argv[1])); end = read["next"]; open(sys.argv[2], "a", errors="replace").write(read.get("contents", "")); print(end)' "$directory/serial.json" "$serial"); then
			offset=$next
		fi
		grep -aq "$1" "$serial" && return 0
		sleep 10
	done
	return 1
}
[ -n "$dry" ] || wait_for "^bench-client-ready" 600 || { echo "cloud/gcp_bench.sh: the client did not start" >&2; exit 1; }
round=0
for guest in $order; do
	round=$((round + 1))
	server="$name-$round-$guest"
	instances+=("$server")
	case "$guest" in
	base-kernel | baseline)
		image=$name
		[ "$guest" = base-kernel ] || image=$name-baseline
		cloud gcloud compute instances create "$server" "${common[@]}" "${disk[@]}" "${small[@]}" --machine-type="$machine" --image="$image" --no-shielded-secure-boot ${profile:+--performance-monitoring-unit=architectural}
		;;
	linux | linux-tokio | linux-tuned)
		# With --profile, the performance counters perf samples, and an external address, through which Debian's mirror gives perf; the firewall still admits only the run's own addresses.
		linux_common=("${common[@]}")
		[ -z "$profile" ] || linux_common=("${common[@]/,no-address/}")
		cloud gcloud compute instances create "$server" "${linux_common[@]}" "${disk[@]}" --machine-type="$machine" \
			--image-family="$debian" --image-project=debian-cloud --metadata-from-file=startup-script="$directory/linux.sh" --metadata=bench-variant="$guest" ${profile:+--performance-monitoring-unit=architectural}
		;;
	esac
	address=10.128.0.3
	if [ -z "$dry" ]; then
		address=$(gcloud compute instances describe "$server" --zone="$zone" --format='get(networkInterfaces[0].networkIP)')
		# Where GCE put the server, and the client, under the placement policy: how near they are.
		mkdir -p "$results"
		for instance in "$name-client" "$server"; do
			echo "$round $instance $(gcloud compute instances describe "$instance" --zone="$zone" --format='value(resourceStatus.physicalHost)' 2>/dev/null || true)"
		done >>"$results/$name.hosts"
	fi
	cloud gcloud compute instances add-metadata "$name-client" --zone="$zone" --metadata=bench-server="$round $guest $address"
	if [ -z "$dry" ] && ! wait_for "^bench-round-done $round\b" "$round_seconds"; then
		echo "cloud/gcp_bench.sh: the client did not finish round $round; its serial output is kept" >&2
		exit 1
	fi
	# The server's serial output kept, and the server gone before the next, within the quotas, even with --keep.
	if [ -z "$dry" ]; then
		mkdir -p "$results"
		timeout 60 gcloud compute instances get-serial-port-output "$server" --zone="$zone" >"$results/$server.serial.log" 2>/dev/null || true
	fi
	cloud gcloud compute instances delete "$server" --zone="$zone" --quiet
done
cloud gcloud compute instances add-metadata "$name-client" --zone="$zone" --metadata=bench-server=end
[ -z "$dry" ] || exit 0

mkdir -p "$results"
# The offers the run measured, from --offered FILE, as FILE says them, beside its results.
[ -z "$offered_file" ] || cp "$offered_file" "$results/$name.offered"
grep -a "^bench-result " "$serial" | tr -d '\r' >"$results/$name.results" || true
grep -a "^bench-tcp " "$serial" | tr -d '\r' >"$results/$name.tcp" || true
# The table's status, a failed measurement's 1, kept until the profiles are named too.
status=0
python3 -I - "$results/$name.results" "$results/$name.json" "$machine" "$client" <<'EOF' || status=$?
import json, sys

rows = []
for line in open(sys.argv[1]):
    try:
        _, round_, guest, test, case, output = line.rstrip("\n").split(" ", 5)
        result = json.loads(output)
        row = {"round": int(round_), "guest": guest, "test": test, "case": case,
               "requests_per_second": result.get("requests_per_second"),
               "p50_us": float(result["p50_us"]), "p99_us": float(result["p99_us"]),
               "offered_requests_per_second": result.get("offered_requests_per_second"), "send_delay_p99_us": result.get("send_delay_p99_us"),
               "busy_cpus": result.get("busy_cpus"), "stolen_cpus": result.get("stolen_cpus"), "cpu_us": result.get("cpu_us"),
               "client_cpus": result.get("client_cpus"), "client_busy_cpus": result.get("client_busy_cpus"), "client_sampled": result.get("client_sampled"),
               "achieved_ratio": result.get("achieved_ratio"), "in_flight": result.get("in_flight"), "client_behind": result.get("client_behind"),
               "oha_processes": result.get("oha_processes"), "min_process_achieved_ratio": result.get("min_process_achieved_ratio"), "errors": result.get("errors"),
               "slowest": result.get("slowest")}
        if test in ("echo", "echo-offered"):
            row["megabytes_per_second"] = row["requests_per_second"] * int(case.split("x")[1]) / 1e6
    except (ValueError, KeyError, TypeError, IndexError):
        fields = line.rstrip("\n").split(" ", 5)
        row = {"round": fields[1] if len(fields) > 1 else "?", "guest": fields[2] if len(fields) > 2 else "?",
               "test": fields[3] if len(fields) > 3 else "?", "case": fields[4] if len(fields) > 4 else "?",
               "error": line.strip()[:200]}
    rows.append(row)
json.dump({"server": sys.argv[3], "client": sys.argv[4], "rows": rows}, open(sys.argv[2], "w"), indent=2)
print(f"{'round':5} {'guest':12} {'test':12} {'case':10} {'requests/s':>12} {'MB/s':>9} {'p50 µs':>9} {'p99 µs':>9} {'busy CPUs':>9} {'CPU µs/req':>10} {'client CPUs':>11} {'achieved':>8} {'oha':>3} {'in flight':>9}")
for row in rows:
    head = f"{row['round']!s:5} {row['guest']:12} {row['test']:12} {row['case']:10}"
    if "error" in row:
        print(f"{head} failed: {row['error']}")
        continue
    rate = f"{row['requests_per_second']:12.0f}" if row["requests_per_second"] is not None else f"{'':12}"
    megabytes = f"{row['megabytes_per_second']:9.1f}" if "megabytes_per_second" in row else f"{'':9}"
    cpu = f" {row['busy_cpus']:9.2f} {row['cpu_us']:10.2f}" if row.get("cpu_us") is not None else ""
    if row.get("client_busy_cpus") is not None:
        cpu += f" {row['client_busy_cpus']:11.2f}"
    elif row.get("client_sampled") is False:
        cpu += f" {'failed':>11}"
    elif row.get("achieved_ratio") is not None:
        cpu += f" {'':11}"
    # A paced measurement's share of its offered rate achieved, its oha processes, its requests in flight, and whether the client fell behind.
    if row.get("achieved_ratio") is not None:
        processes = f"{row['oha_processes']:3d}" if row.get("oha_processes") is not None else f"{'':3}"
        in_flight = f"{row['in_flight']:9.1f}" if row.get("in_flight") is not None else f"{'':9}"
        cpu += f" {row['achieved_ratio']:8.3f} {processes} {in_flight}" + (" client behind" if row.get("client_behind") else "")
    print(f"{head} {rate} {megabytes} {row['p50_us']:9.0f} {row['p99_us']:9.0f}{cpu}")
sys.exit(1 if not rows or any("error" in row for row in rows) else 0)
EOF
echo "cloud/gcp_bench.sh: results in $results/$name.json; each guest's medians by \`cargo bake cloud:benchmark:medians $results/$name.json\`" >&2
# Each profile, as the client said it, named with its guest's ELF.
if [ -n "$profile" ]; then
	cp "$directory/bench.elf" "$results/$name.elf"
	[ -z "$baseline" ] || cp "$directory/baseline.elf" "$results/$name-baseline.elf"
	grep -a "^bench-profile " "$serial" | tr -d '\r' | while read -r _ round measurement line; do
		echo "$line" >>"$results/$name-$round-$measurement.profile"
	done
	for file in "$results/$name"-*.profile; do
		[ -e "$file" ] || continue
		# The round's guest, from the order, says which ELF names it.
		round=${file#"$results/$name"-} round=${round%%-*}
		elf="$results/$name.elf"
		case "$(cut -d' ' -f"$round" <<<"$(echo $order)")" in
		baseline) elf="$results/$name-baseline.elf" ;;
		# Linux's, perf's flat profile, which perf has named already.
		linux*) elf="" ;;
		esac
		if [ -n "$elf" ]; then
			python3 -I bench/profile.py "$elf" "$file" >"${file%.profile}.profile.txt" 2>&1 || true
		else
			# With Rust's names demangled, where this host has llvm-cxxfilt, which perf 6.12 may leave in their v0 mangling.
			cxxfilt=$(llvm_tool cxxfilt BASE_KERNEL_CXXFILT)
			if [ ! -x "$cxxfilt" ] || ! "$cxxfilt" <"$file" >"${file%.profile}.profile.txt"; then
				cp "$file" "${file%.profile}.profile.txt"
			fi
		fi
		echo "--- ${file##*/}"
		if [ -n "$elf" ]; then
			awk 'NR <= 24 { print } /^By symbol/ || NR >= 24 { exit }' "${file%.profile}.profile.txt"
		else
			# In one process, which reads to the end, as a pipe into head would not, failing the script under pipefail.
			awk '!/^#/ && !/^ *$/ && ++shown <= 24' "${file%.profile}.profile.txt"
		fi
	done
	echo "cloud/gcp_bench.sh: profiles in $results/$name-*.profile.txt" >&2
fi
exit "$status"
