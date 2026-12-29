// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;

fn run(rows: &str) -> Run {
    Run::parse(&format!(
        r#"{{"server": "c4a-standard-1", "client": "c4a-standard-8", "rows": [{rows}]}}"#
    ))
    .unwrap()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

const ROWS: &str = r#"
    {"guest": "linux", "test": "http", "case": "64", "requests_per_second": 400000.0, "p50_us": 150.0, "p99_us": 180.0, "busy_cpus": 0.95, "cpu_us": 2.2, "client_busy_cpus": 5.1},
    {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 880000.0, "p50_us": 69.0, "p99_us": 113.0, "busy_cpus": 0.8, "cpu_us": 0.91, "client_busy_cpus": 7.5},
    {"guest": "base-kernel", "test": "echo", "case": "1x64", "requests_per_second": 44000.0, "megabytes_per_second": 2.8, "p50_us": 23.0, "p99_us": 26.0},
    {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 870000.0, "p50_us": 70.0, "p99_us": 115.0, "busy_cpus": 0.79, "cpu_us": 0.92},
    {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 900000.0, "p50_us": 68.0, "p99_us": 112.0, "busy_cpus": 0.81, "cpu_us": 0.9, "client_busy_cpus": 7.6},
    {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 890000.0, "p50_us": 69.0, "p99_us": 116.0, "busy_cpus": 0.8, "cpu_us": 0.91, "client_busy_cpus": 7.7},
    {"guest": "linux", "test": "http", "case": "64", "error": "garbled"}
"#;

#[test]
fn summarizes_each_guest_of_each_measurement_in_the_order_measured() {
    let summary = summarize(&run(ROWS), &[], &[]);
    assert_eq!(
        (summary.server.as_str(), summary.client.as_str()),
        ("c4a-standard-1", "c4a-standard-8")
    );
    let names: Vec<(&str, &str)> = summary
        .measurements
        .iter()
        .map(|measurement| (measurement.test.as_str(), measurement.case.as_str()))
        .collect();
    assert_eq!(names, [("http", "64"), ("echo", "1x64")]);
    let http = &summary.measurements[0];
    let guests: Vec<(&str, usize, usize)> = http
        .guests
        .iter()
        .map(|guest| (guest.guest.as_str(), guest.rounds, guest.failed))
        .collect();
    assert_eq!(guests, [("base-kernel", 4, 0), ("linux", 1, 1)]);
    let ours = &http.guests[0];
    // An even number of rounds: the mean of the middle two.
    assert_eq!(
        ours.spread(Metric::RequestsPerSecond),
        Some(&Spread {
            metric: Metric::RequestsPerSecond,
            median: 885000.0,
            minimum: 870000.0,
            maximum: 900000.0,
            rounds: 4
        })
    );
    // An odd number of rounds, three of the four having the client's CPUs: the middle one.
    let client = ours.spread(Metric::ClientBusyCpus).unwrap();
    assert_eq!(
        (client.median, client.minimum, client.maximum, client.rounds),
        (7.6, 7.5, 7.7, 3)
    );
    assert_eq!(ours.spread(Metric::MegabytesPerSecond), None);
    let echo = &summary.measurements[1].guests[0];
    assert_eq!(
        echo.spread(Metric::MegabytesPerSecond)
            .map(|spread| spread.median),
        Some(2.8)
    );
    assert_eq!(echo.spread(Metric::CpuPerRequest), None);
}

#[test]
fn keeps_only_the_tests_and_cases_asked_for() {
    let rows = run(ROWS);
    let only = |tests: &[&str], cases: &[&str]| -> Vec<(String, String)> {
        summarize(&rows, &strings(tests), &strings(cases))
            .measurements
            .into_iter()
            .map(|measurement| (measurement.test, measurement.case))
            .collect()
    };
    let http = ("http".to_owned(), "64".to_owned());
    let echo = ("echo".to_owned(), "1x64".to_owned());
    assert_eq!(only(&["echo"], &[]), std::slice::from_ref(&echo));
    assert_eq!(only(&[], &["64"]), [http]);
    assert_eq!(only(&["http", "echo"], &["1x64"]), [echo]);
    assert_eq!(only(&["echo"], &["64"]), []);
}

#[test]
fn shows_each_measurement_with_the_columns_any_guest_has() {
    let text = summarize(&run(ROWS), &[], &[]).to_string();
    assert_eq!(
        text,
        "c4a-standard-1 server, c4a-standard-8 client: each guest's median [minimum, maximum] over its rounds\n\
         http 64: requests/s | p50 µs | p99 µs | busy CPUs | CPU µs/request | client busy CPUs\n\
         \x20 base-kernel  4 rounds  885000 [870000, 900000] | 69 [68, 70] | 114 [112, 116] | 0.80 [0.79, 0.81] | 0.91 [0.90, 0.92] | 7.60 [7.50, 7.70] (n=3)\n\
         \x20 linux        1 round, 1 failed  400000 [400000, 400000] | 150 [150, 150] | 180 [180, 180] | 0.95 [0.95, 0.95] | 2.20 [2.20, 2.20] | 5.10 [5.10, 5.10]\n\
         echo 1x64: requests/s | MB/s | p50 µs | p99 µs\n\
         \x20 base-kernel  1 round  44000 [44000, 44000] | 2.8 [2.8, 2.8] | 23 [23, 23] | 26 [26, 26]\n"
    );
}

#[test]
fn marks_what_a_guest_lacks_that_another_has() {
    let text = summarize(
        &run(r#"
            {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 880000.0, "p50_us": 69.0, "p99_us": 115.0, "client_busy_cpus": 7.5},
            {"guest": "linux", "test": "http", "case": "64", "requests_per_second": 400000.0, "p50_us": 150.0, "p99_us": 180.0}
        "#),
        &[],
        &[],
    )
    .to_string();
    assert!(text.ends_with("  linux        1 round  400000 [400000, 400000] | 150 [150, 150] | 180 [180, 180] | -\n"), "{text}");
}

#[test]
fn shows_the_offered_rate_before_the_rate_achieved_and_the_share_of_it_achieved_after() {
    let text = summarize(
        &run(r#"
            {"guest": "base-kernel", "test": "http-offered", "case": "64", "offered_requests_per_second": 375000.0, "requests_per_second": 374990.0, "p50_us": 40.0, "p99_us": 60.0, "send_delay_p99_us": 2.4, "achieved_ratio": 0.99997, "in_flight": 15.0, "client_behind": false, "oha_processes": 4, "min_process_achieved_ratio": 0.9999}
        "#),
        &[],
        &[],
    )
    .to_string();
    assert!(
        text.ends_with(
            "http-offered 64: offered/s | requests/s | p50 µs | p99 µs | send delay p99 µs | achieved/offered | in flight | oha processes | least process achieved/offered\n\
             \x20 base-kernel  1 round  375000 [375000, 375000] | 374990 [374990, 374990] | 40 [40, 40] | 60 [60, 60] | 2.4 [2.4, 2.4] | 1.000 [1.000, 1.000] | 15.0 [15.0, 15.0] | 4 [4, 4] | 1.000 [1.000, 1.000]\n"
        ),
        "{text}"
    );
}
