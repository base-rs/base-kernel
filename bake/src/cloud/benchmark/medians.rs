// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Each guest's median, minimum and maximum of each measurement over a run's rounds.

use super::run::{Row, Run};
use serde::Serialize;
use std::fmt;

/// What a row measures, in the order a summary shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Metric {
    #[serde(rename = "offered_requests_per_second")]
    OfferedRequestsPerSecond,
    #[serde(rename = "requests_per_second")]
    RequestsPerSecond,
    #[serde(rename = "megabytes_per_second")]
    MegabytesPerSecond,
    #[serde(rename = "p50_us")]
    MedianLatency,
    #[serde(rename = "p99_us")]
    TailLatency,
    #[serde(rename = "send_delay_p99_us")]
    SendDelay,
    #[serde(rename = "busy_cpus")]
    BusyCpus,
    #[serde(rename = "cpu_us")]
    CpuPerRequest,
    #[serde(rename = "client_busy_cpus")]
    ClientBusyCpus,
    #[serde(rename = "achieved_ratio")]
    AchievedRatio,
    #[serde(rename = "in_flight")]
    InFlight,
    #[serde(rename = "oha_processes")]
    OhaProcesses,
    #[serde(rename = "min_process_achieved_ratio")]
    MinProcessAchievedRatio,
}

impl Metric {
    pub const ALL: [Self; 13] = [
        Self::OfferedRequestsPerSecond,
        Self::RequestsPerSecond,
        Self::MegabytesPerSecond,
        Self::MedianLatency,
        Self::TailLatency,
        Self::SendDelay,
        Self::BusyCpus,
        Self::CpuPerRequest,
        Self::ClientBusyCpus,
        Self::AchievedRatio,
        Self::InFlight,
        Self::OhaProcesses,
        Self::MinProcessAchievedRatio,
    ];

    /// The row's value of this metric, where it has one.
    pub fn of(self, row: &Row) -> Option<f64> {
        match self {
            Self::OfferedRequestsPerSecond => row.offered_requests_per_second,
            Self::RequestsPerSecond => row.requests_per_second,
            Self::MegabytesPerSecond => row.megabytes_per_second,
            Self::MedianLatency => row.p50_us,
            Self::TailLatency => row.p99_us,
            Self::SendDelay => row.send_delay_p99_us,
            Self::BusyCpus => row.busy_cpus,
            Self::CpuPerRequest => row.cpu_us,
            Self::ClientBusyCpus => row.client_busy_cpus,
            Self::AchievedRatio => row.achieved_ratio,
            Self::InFlight => row.in_flight,
            Self::OhaProcesses => row.oha_processes,
            Self::MinProcessAchievedRatio => row.min_process_achieved_ratio,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::OfferedRequestsPerSecond => "offered/s",
            Self::RequestsPerSecond => "requests/s",
            Self::MegabytesPerSecond => "MB/s",
            Self::MedianLatency => "p50 µs",
            Self::TailLatency => "p99 µs",
            Self::SendDelay => "send delay p99 µs",
            Self::BusyCpus => "busy CPUs",
            Self::CpuPerRequest => "CPU µs/request",
            Self::ClientBusyCpus => "client busy CPUs",
            Self::AchievedRatio => "achieved/offered",
            Self::InFlight => "in flight",
            Self::OhaProcesses => "oha processes",
            Self::MinProcessAchievedRatio => "least process achieved/offered",
        }
    }

    /// Decimal places to show: none for rates, offered or measured, latencies in whole microseconds and oha's processes, one for megabytes, send delays and requests in flight, two for CPUs, and three for shares of an offered rate achieved.
    fn precision(self) -> usize {
        match self {
            Self::OfferedRequestsPerSecond
            | Self::RequestsPerSecond
            | Self::MedianLatency
            | Self::TailLatency
            | Self::OhaProcesses => 0,
            Self::MegabytesPerSecond | Self::SendDelay | Self::InFlight => 1,
            Self::BusyCpus | Self::CpuPerRequest | Self::ClientBusyCpus => 2,
            Self::AchievedRatio | Self::MinProcessAchievedRatio => 3,
        }
    }
}

/// A run's summary: its machine types, and each measurement's, in the order the run measured them.
#[derive(Debug, Serialize)]
pub struct Summary {
    pub server: String,
    pub client: String,
    pub measurements: Vec<Measurement>,
}

/// One test and case, such as HTTP at 64 connections (`http`, `64`) or echo of 64 bytes at 256 (`echo`, `256x64`), each guest's summarized, in the order of their names.
#[derive(Debug, Serialize)]
pub struct Measurement {
    pub test: String,
    pub case: String,
    pub guests: Vec<Guest>,
}

/// A guest's rounds of a measurement: how many succeeded and failed, and each metric over those that have it.
#[derive(Debug, Serialize)]
pub struct Guest {
    pub guest: String,
    pub rounds: usize,
    pub failed: usize,
    pub metrics: Vec<Spread>,
}

/// A metric's median, minimum and maximum, over `rounds` rounds: fewer than the guest's when some rounds lack it.
#[derive(Debug, PartialEq, Serialize)]
pub struct Spread {
    pub metric: Metric,
    pub median: f64,
    pub minimum: f64,
    pub maximum: f64,
    pub rounds: usize,
}

impl Spread {
    /// The spread of `values`, of which there is at least one.
    fn of(metric: Metric, mut values: Vec<f64>) -> Self {
        values.sort_by(f64::total_cmp);
        let middle = values.len() / 2;
        let median = if values.len().is_multiple_of(2) {
            (values[middle - 1] + values[middle]) / 2.0
        } else {
            values[middle]
        };
        Self {
            metric,
            median,
            minimum: values[0],
            maximum: values[values.len() - 1],
            rounds: values.len(),
        }
    }
}

/// Summarize `run`'s measurements whose test is one of `tests` and whose case is one of `cases`, either being any when empty.
pub fn summarize(run: &Run, tests: &[String], cases: &[String]) -> Summary {
    let mut measurements: Vec<(&str, &str, Vec<&Row>)> = Vec::new();
    for row in &run.rows {
        if !(tests.is_empty() || tests.contains(&row.test))
            || !(cases.is_empty() || cases.contains(&row.case))
        {
            continue;
        }
        match measurements
            .iter_mut()
            .find(|(test, case, _)| *test == row.test && *case == row.case)
        {
            Some((_, _, rows)) => rows.push(row),
            None => measurements.push((&row.test, &row.case, vec![row])),
        }
    }
    let measurements = measurements
        .into_iter()
        .map(|(test, case, rows)| {
            let mut names: Vec<&str> = rows.iter().map(|row| row.guest.as_str()).collect();
            names.sort_unstable();
            names.dedup();
            let guests = names
                .into_iter()
                .map(|name| {
                    let (failed, measured): (Vec<&Row>, Vec<&Row>) = rows
                        .iter()
                        .filter(|row| row.guest == name)
                        .partition(|row| row.error.is_some());
                    let metrics = Metric::ALL
                        .into_iter()
                        .filter_map(|metric| {
                            let values: Vec<f64> =
                                measured.iter().filter_map(|row| metric.of(row)).collect();
                            (!values.is_empty()).then(|| Spread::of(metric, values))
                        })
                        .collect();
                    Guest {
                        guest: name.to_owned(),
                        rounds: measured.len(),
                        failed: failed.len(),
                        metrics,
                    }
                })
                .collect();
            Measurement {
                test: test.to_owned(),
                case: case.to_owned(),
                guests,
            }
        })
        .collect();
    Summary {
        server: run.server.clone(),
        client: run.client.clone(),
        measurements,
    }
}

impl fmt::Display for Summary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Built whole, as a string cannot fail to be written to, and written once.
        let mut text = format!(
            "{} server, {} client: each guest's median [minimum, maximum] over its rounds\n",
            self.server, self.client
        );
        for measurement in &self.measurements {
            // The columns any guest has, so that every guest's line has the same columns, a guest's missing ones as `-`.
            let columns: Vec<Metric> = Metric::ALL
                .into_iter()
                .filter(|metric| {
                    measurement
                        .guests
                        .iter()
                        .any(|guest| guest.spread(*metric).is_some())
                })
                .collect();
            let labels: Vec<&str> = columns.iter().map(|metric| metric.label()).collect();
            text += &format!(
                "{} {}: {}\n",
                measurement.test,
                measurement.case,
                labels.join(" | ")
            );
            for guest in &measurement.guests {
                let plural = if guest.rounds == 1 { "" } else { "s" };
                let failed = if guest.failed > 0 {
                    format!(", {} failed", guest.failed)
                } else {
                    String::new()
                };
                let cells: Vec<String> = columns
                    .iter()
                    .map(|metric| match guest.spread(*metric) {
                        Some(spread) => spread.cell(guest.rounds),
                        None => "-".to_owned(),
                    })
                    .collect();
                text += &format!(
                    "  {:<12} {} round{plural}{failed}  {}\n",
                    guest.guest,
                    guest.rounds,
                    cells.join(" | ")
                );
            }
        }
        formatter.write_str(&text)
    }
}

impl Guest {
    fn spread(&self, metric: Metric) -> Option<&Spread> {
        self.metrics.iter().find(|spread| spread.metric == metric)
    }
}

impl Spread {
    /// The median and its range, and how many rounds had the metric when fewer than the guest's `rounds` did.
    fn cell(&self, rounds: usize) -> String {
        let precision = self.metric.precision();
        let count = if self.rounds < rounds {
            format!(" (n={})", self.rounds)
        } else {
            String::new()
        };
        format!(
            "{:.precision$} [{:.precision$}, {:.precision$}]{count}",
            self.median, self.minimum, self.maximum
        )
    }
}

#[cfg(test)]
mod tests;
