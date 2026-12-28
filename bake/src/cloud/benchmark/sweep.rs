// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! base-kernel's multiple against Linux at each number of connections of a concurrency sweep, as `design/throughput-against-linux.md` defines them: at equal load, by CPU time per request when every guest was offered the same rate, and by rate, unpaced, with both aggregates over the sweep; and the rates to offer.

use super::medians::{Guest, Measurement, Metric, summarize};
use super::run::Run;
use bake::{Error, Result};
use serde::Serialize;
use std::fmt;

/// A server is saturated, and a client shown to be the limit, at a median of at least this share of its CPUs busy.
pub const SATURATED: f64 = 0.95;
/// A level counts towards the rate aggregate when the Linux reference's median busy CPUs are at least this share of the server's: on one vCPU, Linux shows at most about 95% busy however many connections it serves, and its busy CPUs jump from about 0.72 to 0.94 as its rate stops rising.
pub const REFERENCE_SATURATED: f64 = 0.90;
/// A guest kept up with an offered rate when its median rate achieved is at least this share of it.
pub const KEPT_UP: f64 = 0.99;
/// The share of the rate of the Linux guest serving the least at a level, unpaced, that is offered there: so that every guest can serve it, below its limit.
pub const OFFERED_SHARE: f64 = 0.90;

/// A sweep's results: for each test, each number of connections compared, and both aggregates.
#[derive(Debug, Serialize)]
pub struct Sweep {
    pub server: String,
    pub client: String,
    pub server_cpus: u32,
    pub guest: String,
    pub tests: Vec<Test>,
    pub equal_load: Vec<EqualLoad>,
}

/// One test at equal load: each number of connections at which every guest was offered the same rate, with the least and the geometric mean of the multiples, each absent when it has no level.
#[derive(Debug, Serialize)]
pub struct EqualLoad {
    pub test: String,
    pub levels: Vec<LoadLevel>,
    pub minimum: Option<f64>,
    pub geometric_mean: Option<f64>,
    /// Numbers of connections measured but not compared: lacking a guest or a metric, offered unequal rates, or with the compared guest or every Linux guest behind the offered rate.
    pub incomplete: Vec<u32>,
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

/// One test's levels and aggregates: the rate aggregate over the levels whose Linux reference is saturated, and the CPU aggregate over all of them, each absent when it has no level.
#[derive(Debug, Serialize)]
pub struct Test {
    pub test: String,
    pub levels: Vec<Level>,
    pub rate_aggregate: Option<f64>,
    pub rate_levels: usize,
    pub cpu_aggregate: Option<f64>,
    /// Numbers of connections measured but not compared, lacking a guest or a metric.
    pub incomplete: Vec<u32>,
}

/// How a level's multiple was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// base-kernel's median requests per second divided by the Linux reference's.
    Rate,
    /// The least median CPU time per request of the Linux guests divided by base-kernel's, the client being shown to be the limit.
    Cpu,
}

/// One number of connections: base-kernel's medians, the Linux reference, the Linux guest spending the least CPU time per request, and the multiples.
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
    pub slowest: String,
    pub slowest_requests_per_second: f64,
    pub least: String,
    pub least_cpu_us: f64,
    pub client_limited: bool,
    pub reference_saturated: bool,
    pub multiple: f64,
    pub basis: Basis,
    pub cpu_multiple: f64,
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

/// The server's CPUs: `given`, or else the number its machine type's name ends in, as `c4a-standard-1` ends in one.
pub fn server_cpus(machine: &str, given: Option<u32>) -> Result<u32> {
    given
        .or_else(|| machine.rsplit('-').next().unwrap_or(machine).parse().ok())
        .ok_or_else(|| {
            Error::new(format!(
                "the server's machine type, {machine}, does not end in its CPUs; give them with --server-cpus"
            ))
        })
}

/// Compare `guest` with the guests whose names begin with `linux`, at each number of connections of `run`'s HTTP and echo of `size`-byte messages, on a server of `server_cpus` CPUs.
pub fn compare(run: &Run, guest: &str, size: u32, server_cpus: u32) -> Sweep {
    let summary = summarize(run, &[], &[]);
    let measured = |test: &str| {
        let mut measured: Vec<(u32, &Measurement)> = summary
            .measurements
            .iter()
            .filter(|measurement| measurement.test == test)
            .filter_map(|measurement| Some((connections(measurement, size)?, measurement)))
            .collect();
        measured.sort_by_key(|(connections, _)| *connections);
        measured
    };
    let tests = ["http", "echo"]
        .into_iter()
        .map(|test| {
            let mut levels = Vec::new();
            let mut incomplete = Vec::new();
            for (connections, measurement) in measured(test) {
                let client_cpus = client_cpus(run, measurement, guest);
                match level(measurement, connections, guest, server_cpus, client_cpus) {
                    Some(level) => levels.push(level),
                    None => incomplete.push(connections),
                }
            }
            let rated: Vec<f64> = levels
                .iter()
                .filter(|level| level.reference_saturated)
                .map(|level| level.multiple)
                .collect();
            let costed: Vec<f64> = levels.iter().map(|level| level.cpu_multiple).collect();
            Test {
                test: test.to_owned(),
                rate_aggregate: geometric_mean(&rated),
                rate_levels: rated.len(),
                cpu_aggregate: geometric_mean(&costed),
                levels,
                incomplete,
            }
        })
        .filter(|test| !(test.levels.is_empty() && test.incomplete.is_empty()))
        .collect();
    let equal_load = ["http-offered", "echo-offered"]
        .into_iter()
        .map(|test| {
            let mut levels = Vec::new();
            let mut incomplete = Vec::new();
            for (connections, measurement) in measured(test) {
                match load_level(measurement, connections, guest) {
                    Some(level) => levels.push(level),
                    None => incomplete.push(connections),
                }
            }
            let multiples: Vec<f64> = levels.iter().map(|level| level.multiple).collect();
            EqualLoad {
                test: test.to_owned(),
                minimum: multiples.iter().copied().min_by(f64::total_cmp),
                geometric_mean: geometric_mean(&multiples),
                levels,
                incomplete,
            }
        })
        .filter(|test| !(test.levels.is_empty() && test.incomplete.is_empty()))
        .collect();
    Sweep {
        server: summary.server.clone(),
        client: summary.client.clone(),
        server_cpus,
        guest: guest.to_owned(),
        tests,
        equal_load,
    }
}

/// The rates to offer at each number of connections of `sweep`'s unpaced tests whose Linux reference is saturated: `OFFERED_SHARE` of the rate of the Linux guest serving the least there.
pub fn offered(sweep: &Sweep) -> Offered {
    let offers = sweep
        .tests
        .iter()
        .flat_map(|test| {
            test.levels
                .iter()
                .filter(|level| level.reference_saturated)
                .map(|level| Offer {
                    test: test.test.clone(),
                    connections: level.connections,
                    requests_per_second: (OFFERED_SHARE * level.slowest_requests_per_second).round()
                        as u64,
                })
        })
        .collect();
    Offered { offers }
}

/// A level at an offered rate: compared only where `name` and every Linux guest were offered the same rate, `name` kept up with it, and a Linux guest did.
fn load_level(measurement: &Measurement, connections: u32, name: &str) -> Option<LoadLevel> {
    let ours = measurement
        .guests
        .iter()
        .find(|guest| guest.guest == name)?;
    let offered = median(ours, Metric::OfferedRequestsPerSecond)?;
    let ours = medians(ours)?;
    if ours.rate < KEPT_UP * offered {
        return None;
    }
    let mut kept = Vec::new();
    let mut behind = Vec::new();
    for guest in measurement
        .guests
        .iter()
        .filter(|guest| guest.guest.starts_with("linux"))
    {
        if median(guest, Metric::OfferedRequestsPerSecond)? != offered {
            return None;
        }
        let medians = medians(guest)?;
        if medians.rate < KEPT_UP * offered {
            behind.push(guest.guest.clone());
        } else {
            kept.push((guest.guest.as_str(), medians));
        }
    }
    let least = kept.iter().min_by(|a, b| a.1.cpu.total_cmp(&b.1.cpu))?;
    Some(LoadLevel {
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

/// The median of the client's CPUs over `guest`'s rounds of `measurement` that sampled it.
fn client_cpus(run: &Run, measurement: &Measurement, guest: &str) -> Option<f64> {
    let mut cpus: Vec<f64> = run
        .rows
        .iter()
        .filter(|row| {
            row.guest == guest && row.test == measurement.test && row.case == measurement.case
        })
        .filter_map(|row| row.client_cpus)
        .collect();
    cpus.sort_by(f64::total_cmp);
    cpus.get(cpus.len() / 2).copied()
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
        .filter(|guest| guest.guest.starts_with("linux"))
        .map(|guest| Some((guest.guest.as_str(), medians(guest)?)))
        .collect::<Option<_>>()?;
    let reference = linux.iter().max_by(|a, b| a.1.rate.total_cmp(&b.1.rate))?;
    // Never empty, as the reference was found in it.
    let slowest = linux
        .iter()
        .min_by(|a, b| a.1.rate.total_cmp(&b.1.rate))
        .unwrap_or(reference);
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
        slowest: slowest.0.to_owned(),
        slowest_requests_per_second: slowest.1.rate,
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
            let aggregate = |value: Option<f64>| {
                value.map_or_else(|| "none".to_owned(), |value| format!("{value:.2}x"))
            };
            text += &format!(
                "  at equal load: least {}, geometric mean {}, of CPU time per request over {} levels\n",
                aggregate(test.minimum),
                aggregate(test.geometric_mean),
                test.levels.len()
            );
            if !test.incomplete.is_empty() {
                let incomplete: Vec<String> = test.incomplete.iter().map(u32::to_string).collect();
                text += &format!(
                    "  not compared, lacking a guest or a metric, offered unequal rates, or behind them: {} connections\n",
                    incomplete.join(", ")
                );
            }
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
            let aggregate = |value: Option<f64>| {
                value.map_or_else(|| "none".to_owned(), |value| format!("{value:.2}x"))
            };
            text += &format!(
                "  rate aggregate: {}, the geometric mean over the {} of {} levels whose Linux reference is at least {:.0}% busy\n  CPU aggregate: {}, the geometric mean over all {} levels\n",
                aggregate(test.rate_aggregate),
                test.rate_levels,
                test.levels.len(),
                REFERENCE_SATURATED * 100.0,
                aggregate(test.cpu_aggregate),
                test.levels.len()
            );
            if !test.incomplete.is_empty() {
                let incomplete: Vec<String> = test.incomplete.iter().map(u32::to_string).collect();
                text += &format!(
                    "  not compared, lacking a guest or a metric: {} connections\n",
                    incomplete.join(", ")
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
