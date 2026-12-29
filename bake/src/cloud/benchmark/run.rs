// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A run's results, as `cloud/gcp_bench.sh` writes them, `target/cloud/gcp-bench/NAME.json`: the machine types, and one row for each measurement of each round.

use bake::{Error, Result};
use serde::Deserialize;
use std::path::Path;

/// A run: its server's and client's machine types, and its rows, in the order they were measured.
#[derive(Debug, Deserialize)]
pub struct Run {
    pub server: String,
    pub client: String,
    pub rows: Vec<Row>,
}

/// One measurement of one round: which guest, test and case, and what was measured, each value absent where the measurement does not have it, as a ping has no rate, or a round whose client was not sampled has no client CPUs; or, for a measurement that failed, its error instead.
#[derive(Debug, Deserialize)]
pub struct Row {
    pub guest: String,
    pub test: String,
    pub case: String,
    pub error: Option<String>,
    pub offered_requests_per_second: Option<f64>,
    pub requests_per_second: Option<f64>,
    pub megabytes_per_second: Option<f64>,
    pub p50_us: Option<f64>,
    pub p99_us: Option<f64>,
    pub send_delay_p99_us: Option<f64>,
    pub busy_cpus: Option<f64>,
    pub cpu_us: Option<f64>,
    pub client_busy_cpus: Option<f64>,
    pub client_cpus: Option<f64>,
    /// A paced measurement's rate achieved over its offered rate; its requests in flight, its rate achieved times its median latency; and whether the client fell behind: short of 98% of the rate while the server's busy CPUs were below 90% of its CPUs and fewer than half its connections had a request in flight.
    pub achieved_ratio: Option<f64>,
    pub in_flight: Option<f64>,
    pub client_behind: Option<bool>,
    /// A paced HTTP measurement's oha processes, over which its offered rate was split, and the least share of its own offered rate any of them achieved.
    pub oha_processes: Option<f64>,
    pub min_process_achieved_ratio: Option<f64>,
}

impl Run {
    /// Read a run's results from `path`.
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| Error::with_source(path.display().to_string(), error))?;
        Self::parse(&text).map_err(|error| Error::with_source(path.display().to_string(), error))
    }

    /// Parse a run's results.
    pub fn parse(text: &str) -> serde_json::Result<Self> {
        serde_json::from_str(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rows_with_absent_and_null_values_and_failures() {
        let run = Run::parse(
            r#"{"server": "c4a-standard-1", "client": "c4a-standard-8", "rows": [
                {"round": 1, "guest": "base-kernel", "test": "ping", "case": "200", "requests_per_second": null, "p50_us": 33.0, "p99_us": 55.0},
                {"round": "?", "guest": "linux", "test": "http", "case": "64", "error": "bench-result 2 linux http 64 garbled"},
                {"round": 3, "guest": "base-kernel", "test": "http-offered", "case": "256", "offered_requests_per_second": 333192.0, "requests_per_second": 290000.0, "p50_us": 380.0, "p99_us": 900.0, "achieved_ratio": 0.87, "in_flight": 110.2, "client_behind": false, "oha_processes": 4, "min_process_achieved_ratio": 0.85}
            ]}"#,
        )
        .unwrap();
        let paced = &run.rows[2];
        assert_eq!(
            (
                paced.achieved_ratio,
                paced.in_flight,
                paced.client_behind,
                paced.oha_processes,
                paced.min_process_achieved_ratio
            ),
            (Some(0.87), Some(110.2), Some(false), Some(4.0), Some(0.85))
        );
        assert_eq!(
            (run.rows[0].achieved_ratio, run.rows[0].client_behind),
            (None, None)
        );
        assert_eq!(
            (run.server.as_str(), run.client.as_str(), run.rows.len()),
            ("c4a-standard-1", "c4a-standard-8", 3)
        );
        let ping = &run.rows[0];
        assert_eq!(
            (ping.guest.as_str(), ping.test.as_str(), ping.case.as_str()),
            ("base-kernel", "ping", "200")
        );
        assert_eq!(
            (
                ping.requests_per_second,
                ping.p50_us,
                ping.cpu_us,
                ping.error.as_deref()
            ),
            (None, Some(33.0), None, None)
        );
        assert_eq!(
            run.rows[1].error.as_deref(),
            Some("bench-result 2 linux http 64 garbled")
        );
    }

    #[test]
    fn names_the_file_it_cannot_read_or_parse() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.json");
        assert!(
            Run::read(&missing)
                .unwrap_err()
                .to_string()
                .contains("missing.json")
        );
        let garbled = directory.path().join("garbled.json");
        std::fs::write(&garbled, "{").unwrap();
        assert!(
            Run::read(&garbled)
                .unwrap_err()
                .to_string()
                .contains("garbled.json")
        );
        let good = directory.path().join("good.json");
        std::fs::write(&good, r#"{"server": "s", "client": "c", "rows": []}"#).unwrap();
        assert!(Run::read(&good).unwrap().rows.is_empty());
    }
}
