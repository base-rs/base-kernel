// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! base-kernel's multiple against Linux at each number of connections of a concurrency sweep, as `design/throughput-against-linux.md` defines it: at equal load, by CPU time per request where every guest was offered the same rate; and unpaced, with both aggregates over the sweep. And the rates to offer.

use super::medians::{Guest, Measurement, Metric, Summary, summarize};
use super::run::Run;
use bake::{Error, Result};
use serde::Serialize;
use std::fmt;

/// A server is saturated, and a client shown to be the limit, at a median of at least this share of its CPUs busy.
pub const SATURATED: f64 = 0.95;
/// Linux is saturated at a number of connections, which then counts toward the requirement and the unpaced aggregate, when its reference's median busy CPUs, unpaced, are at least this share of the server's: on one vCPU, Linux shows at most about 95% busy however many connections it serves, and its busy CPUs jump from about 0.72 to 0.94 as its rate stops rising.
pub const REFERENCE_SATURATED: f64 = 0.90;
/// A guest kept up with an offered rate when its median rate achieved is at least this share of it.
pub const KEPT_UP: f64 = 0.99;
/// The least multiple at equal load the requirement allows at any number of connections at which Linux is saturated.
pub const REQUIRED: f64 = 2.0;
/// The share of the unpaced rate of the Linux guest serving the least at a number of connections that is offered there: so that every guest can serve it, below its limit.
pub const OFFERED_SHARE: f64 = 0.90;

/// A sweep's results: for each test, each number of connections compared at equal load and unpaced, and the aggregates.
#[derive(Debug, Serialize)]
pub struct Sweep {
    pub server: String,
    pub client: String,
    pub server_cpus: u32,
    pub guest: String,
    pub equal_load: Vec<EqualLoad>,
    pub tests: Vec<Test>,
}

/// One test at equal load: each number of connections at which every guest was offered the same rate, with the least and the geometric mean of the multiples, each absent when it has no level; those not compared, and why; and those at which Linux is saturated unpaced but which were not offered a rate.
#[derive(Debug, Serialize)]
pub struct EqualLoad {
    pub test: String,
    pub levels: Vec<LoadLevel>,
    pub minimum: Option<f64>,
    pub geometric_mean: Option<f64>,
    pub not_compared: Vec<NotCompared>,
    pub not_offered: Vec<u32>,
    /// Whether the run measured the workload unpaced, without which which numbers of connections Linux saturates is unknown, and so the requirement is not assessed.
    pub assessed: bool,
    /// Whether the requirement holds for the test: assessed, a level compared, each multiple at least `REQUIRED`, the compared guest measured and keeping up at every level offered a rate, its client too, and every level at which Linux is saturated offered one.
    pub holds: bool,
}

/// A number of connections offered a rate but not compared.
#[derive(Debug, Serialize)]
pub struct NotCompared {
    pub connections: u32,
    pub reason: Reason,
}

/// Why a number of connections offered a rate was not compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The compared guest, or a metric of it, is missing, as where its measurements failed: a violation of the requirement where Linux is saturated, as it cannot be shown to hold.
    Unmeasured,
    /// A Linux guest, or a metric of one, is missing.
    Incomplete,
    /// The guests were not all offered the same rate.
    UnequalRates,
    /// The compared guest fell behind the offered rate: a violation of the requirement where Linux is saturated.
    Behind,
    /// The compared guest fell behind the offered rate, but in a majority of its rounds there the client fell behind it, short of 98% of it while the server's busy CPUs were below 90% of its CPUs: the shortfall is likely the client's, but the requirement is still not shown to hold, as with `Unmeasured`.
    ClientBehind,
    /// Every Linux guest fell behind the offered rate.
    LinuxBehind,
}

/// One number of connections at an offered rate: base-kernel's medians, the Linux guest that kept up spending the least CPU time per request, those that fell behind, and the multiple of CPU time per request.
#[derive(Debug, Serialize)]
pub struct LoadLevel {
    pub connections: u32,
    pub offered_requests_per_second: f64,
    pub requests_per_second: f64,
    pub cpu_us: f64,
    pub busy_cpus: f64,
    pub least: String,
    pub least_cpu_us: f64,
    pub behind: Vec<String>,
    pub multiple: f64,
}

/// One test unpaced: its levels; the unpaced aggregate, over the levels whose Linux reference is saturated, of the multiples, each by rate or, where the client is the limit, by CPU time; and the CPU aggregate over all of them; each absent when it has no level.
#[derive(Debug, Serialize)]
pub struct Test {
    pub test: String,
    pub levels: Vec<Level>,
    pub unpaced_aggregate: Option<f64>,
    pub unpaced_levels: usize,
    pub cpu_aggregate: Option<f64>,
    /// Numbers of connections measured but not compared, lacking a guest or a metric.
    pub incomplete: Vec<u32>,
}

/// How an unpaced level's multiple was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// base-kernel's median requests per second divided by the Linux reference's.
    Rate,
    /// The least median CPU time per request of the Linux guests divided by base-kernel's, the client being shown to be the limit.
    Cpu,
}

/// One number of connections, unpaced: base-kernel's medians, the Linux reference, the Linux guest spending the least CPU time per request, and the multiples.
#[derive(Debug, Serialize)]
pub struct Level {
    pub connections: u32,
    pub requests_per_second: f64,
    pub cpu_us: f64,
    pub busy_cpus: f64,
    pub client_busy_cpus: Option<f64>,
    pub client_cpus: Option<f64>,
    pub reference: String,
    pub reference_requests_per_second: f64,
    pub reference_busy_cpus: f64,
    pub least: String,
    pub least_cpu_us: f64,
    pub client_limited: bool,
    pub reference_saturated: bool,
    pub multiple: f64,
    pub basis: Basis,
    pub cpu_multiple: f64,
}

/// The rates to offer, as `cloud/gcp_bench.sh --offered` takes them.
#[derive(Debug, Serialize)]
pub struct Offered {
    pub offers: Vec<Offer>,
}

/// A rate to offer to a test at a number of connections.
#[derive(Debug, Serialize)]
pub struct Offer {
    pub test: String,
    pub connections: u32,
    pub requests_per_second: u64,
}

/// What a guest's level needs: its median requests per second, CPU time per request and busy CPUs.
struct Medians {
    rate: f64,
    cpu: f64,
    busy: f64,
}

fn median(guest: &Guest, metric: Metric) -> Option<f64> {
    guest
        .metrics
        .iter()
        .find(|spread| spread.metric == metric)
        .map(|spread| spread.median)
}

fn medians(guest: &Guest) -> Option<Medians> {
    Some(Medians {
        rate: median(guest, Metric::RequestsPerSecond)?,
        cpu: median(guest, Metric::CpuPerRequest)?,
        busy: median(guest, Metric::BusyCpus)?,
    })
}

fn linux(guest: &&Guest) -> bool {
    guest.guest.starts_with("linux")
}

/// The number of connections of a measurement: its case is `N` for HTTP, and `NxSIZE` for echo, whose `SIZE` must be `size`, unpaced or offered a rate alike.
fn connections(measurement: &Measurement, size: u32) -> Option<u32> {
    if measurement.test.starts_with("http") {
        return measurement.case.parse().ok();
    }
    let (connections, bytes) = measurement.case.split_once('x')?;
    if bytes.parse::<u32>().ok()? != size {
        return None;
    }
    connections.parse().ok()
}

/// `summary`'s measurements of `test`, by number of connections.
fn measured<'a>(summary: &'a Summary, test: &str, size: u32) -> Vec<(u32, &'a Measurement)> {
    let mut measured: Vec<(u32, &Measurement)> = summary
        .measurements
        .iter()
        .filter(|measurement| measurement.test == test)
        .filter_map(|measurement| Some((connections(measurement, size)?, measurement)))
        .collect();
    measured.sort_by_key(|(connections, _)| *connections);
    measured
}

/// Whether Linux is saturated at an unpaced measurement, and the rate of the Linux guest serving the least there, from the Linux guests' median rates and busy CPUs alone; none when one lacks either.
fn capacity(measurement: &Measurement, server_cpus: u32) -> Option<(bool, f64)> {
    let linux: Vec<(f64, f64)> = measurement
        .guests
        .iter()
        .filter(linux)
        .map(|guest| {
            Some((
                median(guest, Metric::RequestsPerSecond)?,
                median(guest, Metric::BusyCpus)?,
            ))
        })
        .collect::<Option<_>>()?;
    let reference = linux.iter().max_by(|a, b| a.0.total_cmp(&b.0))?;
    let slowest = linux
        .iter()
        .map(|guest| guest.0)
        .min_by(f64::total_cmp)
        .unwrap_or(reference.0);
    Some((
        reference.1 >= REFERENCE_SATURATED * f64::from(server_cpus),
        slowest,
    ))
}

/// The server's CPUs: `given`, or else those its machine type's name gives, as `c4a-standard-1` ends in one, and `n2-custom-4-16384` names four after `custom`.
pub fn server_cpus(machine: &str, given: Option<u32>) -> Result<u32> {
    let words: Vec<&str> = machine.split('-').collect();
    let named = match words.iter().position(|word| *word == "custom") {
        Some(custom) => words.get(custom + 1),
        None => words.last(),
    };
    given
        .or_else(|| named.and_then(|word| word.parse().ok()))
        .ok_or_else(|| {
            Error::new(format!(
                "the server's machine type, {machine}, does not name its CPUs; give them with --server-cpus"
            ))
        })
}

/// Compare `guest` with the guests whose names begin with `linux`, at each number of connections of `run`'s HTTP and echo of `size`-byte messages, at equal load and unpaced, on a server of `server_cpus` CPUs.
pub fn compare(run: &Run, guest: &str, size: u32, server_cpus: u32) -> Sweep {
    let summary = summarize(run, &[], &[]);
    let equal_load = ["http", "echo"]
        .into_iter()
        .map(|test| {
            let offered = format!("{test}-offered");
            let mut levels = Vec::new();
            let mut not_compared = Vec::new();
            let offered_levels = measured(&summary, &offered, size);
            for (connections, measurement) in &offered_levels {
                match load_level(run, measurement, *connections, guest) {
                    Ok(level) => levels.push(level),
                    Err(reason) => not_compared.push(NotCompared {
                        connections: *connections,
                        reason,
                    }),
                }
            }
            let unpaced = measured(&summary, test, size);
            let assessed = !unpaced.is_empty();
            let not_offered: Vec<u32> = unpaced
                .into_iter()
                .filter(|(_, measurement)| {
                    capacity(measurement, server_cpus).is_some_and(|(saturated, _)| saturated)
                })
                .map(|(connections, _)| connections)
                .filter(|connections| {
                    !offered_levels
                        .iter()
                        .any(|(offered, _)| offered == connections)
                })
                .collect();
            let multiples: Vec<f64> = levels.iter().map(|level| level.multiple).collect();
            let minimum = multiples.iter().copied().min_by(f64::total_cmp);
            let holds = assessed
                && minimum.is_some_and(|minimum| minimum >= REQUIRED)
                && not_offered.is_empty()
                && !not_compared.iter().any(|level| {
                    matches!(
                        level.reason,
                        Reason::Unmeasured | Reason::Behind | Reason::ClientBehind
                    )
                });
            EqualLoad {
                test: offered,
                minimum,
                assessed,
                holds,
                geometric_mean: geometric_mean(&multiples),
                levels,
                not_compared,
                not_offered,
            }
        })
        .filter(|test| {
            !(test.levels.is_empty() && test.not_compared.is_empty() && test.not_offered.is_empty())
        })
        .collect();
    let tests = ["http", "echo"]
        .into_iter()
        .map(|test| {
            let mut levels = Vec::new();
            let mut incomplete = Vec::new();
            for (connections, measurement) in measured(&summary, test, size) {
                let client_cpus = client_cpus(run, measurement, guest);
                match level(measurement, connections, guest, server_cpus, client_cpus) {
                    Some(level) => levels.push(level),
                    None => incomplete.push(connections),
                }
            }
            let unpaced: Vec<f64> = levels
                .iter()
                .filter(|level| level.reference_saturated)
                .map(|level| level.multiple)
                .collect();
            let costed: Vec<f64> = levels.iter().map(|level| level.cpu_multiple).collect();
            Test {
                test: test.to_owned(),
                unpaced_aggregate: geometric_mean(&unpaced),
                unpaced_levels: unpaced.len(),
                cpu_aggregate: geometric_mean(&costed),
                levels,
                incomplete,
            }
        })
        .filter(|test| !(test.levels.is_empty() && test.incomplete.is_empty()))
        .collect();
    Sweep {
        server: summary.server,
        client: summary.client,
        server_cpus,
        guest: guest.to_owned(),
        equal_load,
        tests,
    }
}

/// The rates to offer at each number of connections of `run`'s unpaced HTTP and echo of `size`-byte messages at which Linux is saturated, on a server of `server_cpus` CPUs: `OFFERED_SHARE` of the rate of the Linux guest serving the least there. It fails when there are none, as an empty file would offer nothing.
pub fn offered(run: &Run, size: u32, server_cpus: u32) -> Result<Offered> {
    let summary = summarize(run, &[], &[]);
    let offers: Vec<Offer> = ["http", "echo"]
        .into_iter()
        .flat_map(|test| {
            measured(&summary, test, size).into_iter().filter_map(
                move |(connections, measurement)| {
                    let (saturated, slowest) = capacity(measurement, server_cpus)?;
                    saturated.then(|| Offer {
                        test: test.to_owned(),
                        connections,
                        requests_per_second: (OFFERED_SHARE * slowest).round() as u64,
                    })
                },
            )
        })
        .collect();
    if offers.is_empty() {
        return Err(Error::new(format!(
            "Linux is not saturated, its reference at least {:.0}% busy, at any number of connections of the run, so there is no rate to offer",
            REFERENCE_SATURATED * 100.0
        )));
    }
    Ok(Offered { offers })
}

/// A level at an offered rate: compared only where `name` and every Linux guest were offered the same rate, `name` kept up with it, and a Linux guest did.
fn load_level(
    run: &Run,
    measurement: &Measurement,
    connections: u32,
    name: &str,
) -> std::result::Result<LoadLevel, Reason> {
    let ours = measurement
        .guests
        .iter()
        .find(|guest| guest.guest == name)
        .ok_or(Reason::Unmeasured)?;
    let offered = median(ours, Metric::OfferedRequestsPerSecond).ok_or(Reason::Unmeasured)?;
    let ours = medians(ours).ok_or(Reason::Unmeasured)?;
    // Whether it kept up depends on its own medians alone, so that what the Linux guests lack cannot hide it.
    if ours.rate < KEPT_UP * offered {
        return Err(if client_behind(run, measurement, name) {
            Reason::ClientBehind
        } else {
            Reason::Behind
        });
    }
    let mut kept = Vec::new();
    let mut behind = Vec::new();
    for guest in measurement.guests.iter().filter(linux) {
        let rate = median(guest, Metric::OfferedRequestsPerSecond).ok_or(Reason::Incomplete)?;
        if rate != offered {
            return Err(Reason::UnequalRates);
        }
        let medians = medians(guest).ok_or(Reason::Incomplete)?;
        if medians.rate < KEPT_UP * offered {
            behind.push(guest.guest.clone());
        } else {
            kept.push((guest.guest.as_str(), medians));
        }
    }
    if kept.is_empty() && behind.is_empty() {
        return Err(Reason::Incomplete);
    }
    let least = kept
        .iter()
        .min_by(|a, b| a.1.cpu.total_cmp(&b.1.cpu))
        .ok_or(Reason::LinuxBehind)?;
    Ok(LoadLevel {
        connections,
        offered_requests_per_second: offered,
        requests_per_second: ours.rate,
        cpu_us: ours.cpu,
        busy_cpus: ours.busy,
        least: least.0.to_owned(),
        least_cpu_us: least.1.cpu,
        behind,
        multiple: least.1.cpu / ours.cpu,
    })
}

/// Whether a majority of `guest`'s measured rounds of `measurement` say the client fell behind its offered rate.
fn client_behind(run: &Run, measurement: &Measurement, guest: &str) -> bool {
    let rounds: Vec<Option<bool>> = run
        .rows
        .iter()
        .filter(|row| {
            row.guest == guest
                && row.test == measurement.test
                && row.case == measurement.case
                && row.error.is_none()
        })
        .map(|row| row.client_behind)
        .collect();
    let behind = rounds
        .iter()
        .filter(|behind| **behind == Some(true))
        .count();
    2 * behind > rounds.len()
}

/// The median of the client's CPUs over `guest`'s rounds of `measurement` that sampled it, the mean of the middle two for an even number, as the medians are.
fn client_cpus(run: &Run, measurement: &Measurement, guest: &str) -> Option<f64> {
    let mut cpus: Vec<f64> = run
        .rows
        .iter()
        .filter(|row| {
            row.guest == guest && row.test == measurement.test && row.case == measurement.case
        })
        .filter_map(|row| row.client_cpus)
        .collect();
    if cpus.is_empty() {
        return None;
    }
    cpus.sort_by(f64::total_cmp);
    Some((cpus[(cpus.len() - 1) / 2] + cpus[cpus.len() / 2]) / 2.0)
}

fn level(
    measurement: &Measurement,
    connections: u32,
    name: &str,
    server_cpus: u32,
    client_cpus: Option<f64>,
) -> Option<Level> {
    let ours = measurement
        .guests
        .iter()
        .find(|guest| guest.guest == name)?;
    let client_busy_cpus = median(ours, Metric::ClientBusyCpus);
    let ours = medians(ours)?;
    let linux: Vec<(&str, Medians)> = measurement
        .guests
        .iter()
        .filter(linux)
        .map(|guest| Some((guest.guest.as_str(), medians(guest)?)))
        .collect::<Option<_>>()?;
    let reference = linux.iter().max_by(|a, b| a.1.rate.total_cmp(&b.1.rate))?;
    // Never empty, as the reference was found in it.
    let least = linux
        .iter()
        .min_by(|a, b| a.1.cpu.total_cmp(&b.1.cpu))
        .unwrap_or(reference);
    let server_cpus = f64::from(server_cpus);
    let client_limited = matches!((client_busy_cpus, client_cpus), (Some(busy), Some(cpus)) if busy >= SATURATED * cpus)
        && ours.busy < SATURATED * server_cpus;
    let cpu_multiple = least.1.cpu / ours.cpu;
    let (multiple, basis) = if client_limited {
        (cpu_multiple, Basis::Cpu)
    } else {
        (ours.rate / reference.1.rate, Basis::Rate)
    };
    Some(Level {
        connections,
        requests_per_second: ours.rate,
        cpu_us: ours.cpu,
        busy_cpus: ours.busy,
        client_busy_cpus,
        client_cpus,
        reference: reference.0.to_owned(),
        reference_requests_per_second: reference.1.rate,
        reference_busy_cpus: reference.1.busy,
        least: least.0.to_owned(),
        least_cpu_us: least.1.cpu,
        client_limited,
        reference_saturated: reference.1.busy >= REFERENCE_SATURATED * server_cpus,
        multiple,
        basis,
        cpu_multiple,
    })
}

fn geometric_mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty())
        .then(|| (values.iter().map(|value| value.ln()).sum::<f64>() / values.len() as f64).exp())
}

fn aggregate(value: Option<f64>) -> String {
    value.map_or_else(|| "none".to_owned(), |value| format!("{value:.2}x"))
}

fn joined(values: &[u32]) -> String {
    let values: Vec<String> = values.iter().map(u32::to_string).collect();
    values.join(", ")
}

impl fmt::Display for Sweep {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Built whole, as a string cannot fail to be written to, and written once.
        let mut text = format!(
            "{} against Linux: {} server of {} {}, {} client; medians of each guest's rounds\n",
            self.guest,
            self.server,
            self.server_cpus,
            if self.server_cpus == 1 { "CPU" } else { "CPUs" },
            self.client
        );
        for test in &self.equal_load {
            text += &format!(
                "{}, each guest offered the same rate\n  {:>11}  {:>10} {:>10} {:>6} {:>5}  {:<11} {:>6}  {:>8}  {}\n",
                test.test,
                "connections",
                "offered/s",
                "requests/s",
                "CPU µs",
                "busy",
                "least CPU",
                "CPU µs",
                "multiple",
                "behind"
            );
            for level in &test.levels {
                let behind = if level.behind.is_empty() {
                    "-".to_owned()
                } else {
                    level.behind.join(", ")
                };
                text += &format!(
                    "  {:>11}  {:>10.0} {:>10.0} {:>6.2} {:>5.2}  {:<11} {:>6.2}  {:>8.2}  {}\n",
                    level.connections,
                    level.offered_requests_per_second,
                    level.requests_per_second,
                    level.cpu_us,
                    level.busy_cpus,
                    level.least,
                    level.least_cpu_us,
                    level.multiple,
                    behind
                );
            }
            text += &format!(
                "  at equal load: least {}, geometric mean {}, of CPU time per request over {} levels\n",
                aggregate(test.minimum),
                aggregate(test.geometric_mean),
                test.levels.len()
            );
            if !test.not_compared.is_empty() {
                let reasons: Vec<String> = test
                    .not_compared
                    .iter()
                    .map(|level| {
                        let reason = match level.reason {
                            Reason::Unmeasured => format!("{} not measured", self.guest),
                            Reason::Incomplete => "lacking a Linux guest or a metric".to_owned(),
                            Reason::UnequalRates => "offered unequal rates".to_owned(),
                            Reason::Behind => {
                                format!("{} fell behind the offered rate", self.guest)
                            }
                            Reason::ClientBehind => {
                                "the client fell behind the offered rate".to_owned()
                            }
                            Reason::LinuxBehind => {
                                "every Linux guest fell behind the offered rate".to_owned()
                            }
                        };
                        format!("{}, {reason}", level.connections)
                    })
                    .collect();
                text += &format!(
                    "  not compared, by number of connections: {}\n",
                    reasons.join("; ")
                );
            }
            if !test.not_offered.is_empty() {
                text += &format!(
                    "  Linux saturated unpaced but not offered a rate, by number of connections: {}\n",
                    joined(&test.not_offered)
                );
            }
            let verdict = if !test.assessed {
                format!(
                    "not assessed: this run has no unpaced measurement of {}, so which numbers of connections Linux saturates is unknown",
                    test.test.trim_end_matches("-offered")
                )
            } else if test.holds {
                "met".to_owned()
            } else {
                "not met".to_owned()
            };
            text += &format!(
                "  requirement, at least {REQUIRED:.0}x at every number of connections at which Linux is saturated: {verdict}\n"
            );
        }
        for test in &self.tests {
            text += &format!(
                "{}, unpaced\n  {:>11}  {:>10} {:>6} {:>5} {:>6}  {:<11} {:>10} {:>5}  {:<11} {:>6}  {:>8} {:<4} {:<6} {:>5}\n",
                test.test,
                "connections",
                "requests/s",
                "CPU µs",
                "busy",
                "client",
                "reference",
                "requests/s",
                "busy",
                "least CPU",
                "CPU µs",
                "multiple",
                "by",
                "counts",
                "CPU ×"
            );
            for level in &test.levels {
                let client = level
                    .client_busy_cpus
                    .map_or_else(|| "-".to_owned(), |busy| format!("{busy:.2}"));
                let basis = match level.basis {
                    Basis::Rate => "rate",
                    Basis::Cpu => "CPU",
                };
                let counts = if level.reference_saturated {
                    "yes"
                } else {
                    "no"
                };
                text += &format!(
                    "  {:>11}  {:>10.0} {:>6.2} {:>5.2} {:>6}  {:<11} {:>10.0} {:>5.2}  {:<11} {:>6.2}  {:>8.2} {:<4} {:<6} {:>5.2}\n",
                    level.connections,
                    level.requests_per_second,
                    level.cpu_us,
                    level.busy_cpus,
                    client,
                    level.reference,
                    level.reference_requests_per_second,
                    level.reference_busy_cpus,
                    level.least,
                    level.least_cpu_us,
                    level.multiple,
                    basis,
                    counts,
                    level.cpu_multiple
                );
            }
            text += &format!(
                "  unpaced aggregate: {}, the geometric mean of the multiples, by rate or, where the client is the limit, by CPU time, over the {} of {} levels whose Linux reference is at least {:.0}% busy\n  CPU aggregate: {}, the geometric mean over all {} levels\n",
                aggregate(test.unpaced_aggregate),
                test.unpaced_levels,
                test.levels.len(),
                REFERENCE_SATURATED * 100.0,
                aggregate(test.cpu_aggregate),
                test.levels.len()
            );
            if !test.incomplete.is_empty() {
                text += &format!(
                    "  not compared, lacking a guest or a metric, by number of connections: {}\n",
                    joined(&test.incomplete)
                );
            }
        }
        formatter.write_str(&text)
    }
}

impl fmt::Display for Offered {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text: String = self
            .offers
            .iter()
            .map(|offer| {
                format!(
                    "{} {} {}\n",
                    offer.test, offer.connections, offer.requests_per_second
                )
            })
            .collect();
        formatter.write_str(&text)
    }
}

#[cfg(test)]
mod tests;
