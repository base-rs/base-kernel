// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! base-kernel's multiple against Linux at each number of connections of a concurrency sweep, and both aggregates over the sweep, as `design/throughput-against-linux.md` defines them.

use super::medians::{Guest, Measurement, Metric, summarize};
use super::run::Run;
use bake::{Error, Result};
use serde::Serialize;
use std::fmt;

/// A server is saturated, and a client shown to be the limit, at a median of at least this share of its CPUs busy.
pub const SATURATED: f64 = 0.95;
/// A level counts towards the rate aggregate when the Linux reference's median busy CPUs are at least this share of the server's: on one vCPU, Linux shows at most about 95% busy however many connections it serves, and its busy CPUs jump from about 0.72 to 0.94 as its rate stops rising.
pub const REFERENCE_SATURATED: f64 = 0.90;

/// A sweep's results: for each test, each number of connections compared, and both aggregates.
#[derive(Debug, Serialize)]
pub struct Sweep {
    pub server: String,
    pub client: String,
    pub server_cpus: u32,
    pub guest: String,
    pub tests: Vec<Test>,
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

/// The number of connections of a measurement: its case is `N` for HTTP, and `NxSIZE` for echo, whose `SIZE` must be `size`.
fn connections(measurement: &Measurement, size: u32) -> Option<u32> {
    if measurement.test == "http" {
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
    let summary = summarize(run, &["http".to_owned(), "echo".to_owned()], &[]);
    let tests = ["http", "echo"]
        .into_iter()
        .map(|test| {
            let mut measured: Vec<(u32, &Measurement)> = summary
                .measurements
                .iter()
                .filter(|measurement| measurement.test == test)
                .filter_map(|measurement| Some((connections(measurement, size)?, measurement)))
                .collect();
            measured.sort_by_key(|(connections, _)| *connections);
            let mut levels = Vec::new();
            let mut incomplete = Vec::new();
            for (connections, measurement) in measured {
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
    Sweep {
        server: summary.server,
        client: summary.client,
        server_cpus,
        guest: guest.to_owned(),
        tests,
    }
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
        for test in &self.tests {
            text += &format!(
                "{}\n  {:>11}  {:>10} {:>6} {:>5} {:>6}  {:<11} {:>10} {:>5}  {:<11} {:>6}  {:>8} {:<4} {:<6} {:>5}\n",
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

#[cfg(test)]
mod tests;
