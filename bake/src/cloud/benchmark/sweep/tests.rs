// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;

fn run(rows: &str) -> Run {
    Run::parse(&format!(
        r#"{{"server": "c4a-standard-1", "client": "c4a-standard-8", "rows": [{rows}]}}"#
    ))
    .unwrap()
}

const ROWS: &str = r#"
    {"guest": "base-kernel", "test": "http", "case": "1", "requests_per_second": 40000.0, "busy_cpus": 0.07, "cpu_us": 1.75, "client_busy_cpus": 0.5, "client_cpus": 8},
    {"guest": "linux", "test": "http", "case": "1", "requests_per_second": 39000.0, "busy_cpus": 0.2, "cpu_us": 5.0},
    {"guest": "linux-tuned", "test": "http", "case": "1", "requests_per_second": 38000.0, "busy_cpus": 0.19, "cpu_us": 4.0},
    {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 900000.0, "busy_cpus": 0.83, "cpu_us": 1.0, "client_busy_cpus": 7.8, "client_cpus": 8},
    {"guest": "linux", "test": "http", "case": "64", "requests_per_second": 450000.0, "busy_cpus": 0.94, "cpu_us": 2.0},
    {"guest": "base-kernel", "test": "http", "case": "256", "requests_per_second": 1000000.0, "busy_cpus": 0.96, "cpu_us": 0.8, "client_busy_cpus": 7.8, "client_cpus": 8},
    {"guest": "base-kernel", "test": "http", "case": "256", "requests_per_second": 1000000.0, "busy_cpus": 0.96, "cpu_us": 0.8, "client_busy_cpus": 7.8, "client_cpus": 8},
    {"guest": "base-kernel", "test": "http", "case": "256", "requests_per_second": 1000000.0, "busy_cpus": 0.96, "cpu_us": 0.8, "client_busy_cpus": 7.0, "client_cpus": 8},
    {"guest": "linux", "test": "http", "case": "256", "requests_per_second": 400000.0, "busy_cpus": 0.95, "cpu_us": 2.4},
    {"guest": "base-kernel", "test": "http", "case": "128", "requests_per_second": 950000.0, "busy_cpus": 0.85, "cpu_us": 0.9, "client_busy_cpus": 6.0, "client_cpus": 8},
    {"guest": "linux", "test": "http", "case": "128", "requests_per_second": 440000.0, "busy_cpus": 0.94, "cpu_us": 2.2},
    {"guest": "base-kernel", "test": "http", "case": "512", "requests_per_second": 900000.0, "busy_cpus": 0.9, "cpu_us": 0.9},
    {"guest": "base-kernel", "test": "http", "case": "1024", "requests_per_second": 850000.0, "busy_cpus": 0.9},
    {"guest": "linux", "test": "http", "case": "1024", "requests_per_second": 370000.0, "busy_cpus": 0.95, "cpu_us": 2.5},
    {"guest": "linux", "test": "http", "case": "2048", "requests_per_second": 360000.0, "busy_cpus": 0.95, "cpu_us": 2.6},
    {"guest": "base-kernel", "test": "http", "case": "4096", "requests_per_second": 800000.0, "busy_cpus": 0.9, "cpu_us": 1.0},
    {"guest": "linux", "test": "http", "case": "4096", "requests_per_second": 350000.0, "busy_cpus": 0.95},
    {"guest": "base-kernel", "test": "http", "case": "8192", "busy_cpus": 0.9, "cpu_us": 1.0},
    {"guest": "linux", "test": "http", "case": "8192", "requests_per_second": 340000.0, "busy_cpus": 0.95, "cpu_us": 2.7},
    {"guest": "base-kernel", "test": "http", "case": "16384", "requests_per_second": 700000.0, "cpu_us": 1.0},
    {"guest": "linux", "test": "http", "case": "16384", "requests_per_second": 330000.0, "busy_cpus": 0.95, "cpu_us": 2.8},
    {"guest": "base-kernel", "test": "http", "case": "many", "requests_per_second": 1.0, "busy_cpus": 1.0, "cpu_us": 1.0},
    {"guest": "base-kernel", "test": "echo", "case": "1x64", "requests_per_second": 45000.0, "busy_cpus": 0.07, "cpu_us": 1.6},
    {"guest": "linux", "test": "echo", "case": "1x64", "requests_per_second": 46000.0, "busy_cpus": 0.24, "cpu_us": 4.8},
    {"guest": "base-kernel", "test": "echo", "case": "8x65536", "requests_per_second": 1.0, "busy_cpus": 1.0, "cpu_us": 1.0},
    {"guest": "base-kernel", "test": "echo", "case": "8xmany", "requests_per_second": 1.0, "busy_cpus": 1.0, "cpu_us": 1.0},
    {"guest": "base-kernel", "test": "echo", "case": "8", "requests_per_second": 1.0, "busy_cpus": 1.0, "cpu_us": 1.0},
    {"guest": "base-kernel", "test": "ping", "case": "200", "p50_us": 20.0}
"#;

#[test]
fn compares_each_number_of_connections_with_the_linux_guests() {
    let sweep = compare(&run(ROWS), "base-kernel", 64, 1);
    assert_eq!(
        (
            sweep.server.as_str(),
            sweep.client.as_str(),
            sweep.server_cpus,
            sweep.guest.as_str()
        ),
        ("c4a-standard-1", "c4a-standard-8", 1, "base-kernel")
    );
    let tests: Vec<&str> = sweep.tests.iter().map(|test| test.test.as_str()).collect();
    assert_eq!(tests, ["http", "echo"]);
    let http = &sweep.tests[0];
    let compared: Vec<u32> = http.levels.iter().map(|level| level.connections).collect();
    assert_eq!(compared, [1, 64, 128, 256]);
    // Without base-kernel, without Linux, or lacking a metric on either side, a level is not compared.
    assert_eq!(http.incomplete, [512, 1024, 2048, 4096, 8192, 16384]);

    // The reference is the Linux guest serving the most, the least the one spending the least CPU time per request.
    let one = &http.levels[0];
    assert_eq!(
        (one.reference.as_str(), one.least.as_str()),
        ("linux", "linux-tuned")
    );
    assert_eq!(
        (one.basis, one.multiple, one.cpu_multiple),
        (Basis::Rate, 40000.0 / 39000.0, 4.0 / 1.75)
    );
    assert!(!one.reference_saturated);
    assert_eq!(
        (one.client_busy_cpus, one.client_cpus),
        (Some(0.5), Some(8.0))
    );

    // A client at least 95% busy, base-kernel below saturation: the multiple is of CPU time per request.
    let limited = &http.levels[1];
    assert!(limited.client_limited && limited.reference_saturated);
    assert_eq!((limited.basis, limited.multiple), (Basis::Cpu, 2.0));
    // A client less busy is not shown to be the limit.
    let unlimited = &http.levels[2];
    assert!(!unlimited.client_limited);
    assert_eq!(
        (unlimited.basis, unlimited.multiple),
        (Basis::Rate, 950000.0 / 440000.0)
    );
    // Nor is one whose base-kernel was saturated, however busy the client; of its three rounds' client CPUs, the median is the middle one.
    let saturated = &http.levels[3];
    assert!(!saturated.client_limited);
    assert_eq!((saturated.basis, saturated.multiple), (Basis::Rate, 2.5));

    // The unpaced aggregate leaves out levels whose reference is under 90% busy; the CPU aggregate does not.
    assert_eq!(http.unpaced_levels, 3);
    let unpaced = (2.0f64 * (950000.0 / 440000.0) * 2.5).powf(1.0 / 3.0);
    assert!((http.unpaced_aggregate.unwrap() - unpaced).abs() < 1e-12);
    let cpu = ((4.0 / 1.75) * 2.0 * (2.2 / 0.9) * 3.0f64).powf(1.0 / 4.0);
    assert!((http.cpu_aggregate.unwrap() - cpu).abs() < 1e-12);

    // Echo of other sizes, and cases naming no size, are left out.
    let echo = &sweep.tests[1];
    assert_eq!(echo.levels.len(), 1);
    assert!(echo.incomplete.is_empty());
    assert_eq!(
        (echo.levels[0].client_busy_cpus, echo.levels[0].client_cpus),
        (None, None)
    );
    assert_eq!((echo.unpaced_aggregate, echo.unpaced_levels), (None, 0));

    // With no rate offered, each number of connections at which Linux is saturated, from the Linux guests alone, is said to be unassessed at equal load; echo has none.
    assert_eq!(sweep.equal_load.len(), 1);
    assert_eq!(
        sweep.equal_load[0].not_offered,
        [64, 128, 256, 1024, 2048, 4096, 8192, 16384]
    );
}

#[test]
fn takes_the_median_of_an_even_number_of_client_samples_as_the_mean_of_the_middle_two() {
    let rows = r#"
        {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 900000.0, "busy_cpus": 0.83, "cpu_us": 1.0, "client_busy_cpus": 7.8, "client_cpus": 8},
        {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 900000.0, "busy_cpus": 0.83, "cpu_us": 1.0, "client_busy_cpus": 7.8, "client_cpus": 4},
        {"guest": "linux", "test": "http", "case": "64", "requests_per_second": 450000.0, "busy_cpus": 0.94, "cpu_us": 2.0}
    "#;
    let level = &compare(&run(rows), "base-kernel", 64, 1).tests[0].levels[0];
    assert_eq!(level.client_cpus, Some(6.0));
}

#[test]
fn leaves_out_a_test_it_has_no_numbers_of_connections_for() {
    let sweep = compare(
        &run(
            r#"{"guest": "base-kernel", "test": "echo", "case": "8x65536", "requests_per_second": 1.0}"#,
        ),
        "base-kernel",
        64,
        1,
    );
    assert!(sweep.tests.is_empty() && sweep.equal_load.is_empty());
    let incomplete = compare(
        &run(
            r#"{"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 1.0}"#,
        ),
        "base-kernel",
        64,
        1,
    );
    assert_eq!(incomplete.tests[0].incomplete, [64]);
    assert_eq!(
        (
            incomplete.tests[0].unpaced_aggregate,
            incomplete.tests[0].cpu_aggregate
        ),
        (None, None)
    );
    assert!(incomplete.equal_load.is_empty());
}

#[test]
fn takes_the_server_cpus_given_or_from_its_machine_type() {
    assert_eq!(server_cpus("c4a-standard-1", None).unwrap(), 1);
    assert_eq!(server_cpus("c4a-highcpu-8", Some(4)).unwrap(), 4);
    assert_eq!(server_cpus("n2-custom-4-16384", None).unwrap(), 4);
    assert_eq!(server_cpus("custom-6-8192", None).unwrap(), 6);
    for machine in ["custom", "n2-standard"] {
        let error = server_cpus(machine, None).unwrap_err().to_string();
        assert!(
            error.contains(machine) && error.contains("--server-cpus"),
            "{error}"
        );
    }
}

#[test]
fn shows_each_level_and_both_aggregates() {
    let rows = r#"
        {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 900000.0, "busy_cpus": 0.83, "cpu_us": 1.0, "client_busy_cpus": 7.8, "client_cpus": 8},
        {"guest": "linux", "test": "http", "case": "64", "requests_per_second": 450000.0, "busy_cpus": 0.94, "cpu_us": 2.0},
        {"guest": "base-kernel", "test": "http", "case": "128", "requests_per_second": 950000.0},
        {"guest": "base-kernel", "test": "echo", "case": "1x64", "requests_per_second": 45000.0, "busy_cpus": 0.07, "cpu_us": 1.6},
        {"guest": "linux", "test": "echo", "case": "1x64", "requests_per_second": 46000.0, "busy_cpus": 0.24, "cpu_us": 4.8}
    "#;
    let text = compare(&run(rows), "base-kernel", 64, 1).to_string();
    assert_eq!(
        text,
        "base-kernel against Linux: c4a-standard-1 server of 1 CPU, c4a-standard-8 client; medians of each guest's rounds\n\
         http-offered, each guest offered the same rate\n\
         \x20 connections   offered/s requests/s CPU µs  busy  least CPU   CPU µs  multiple  behind\n\
         \x20 at equal load: least none, geometric mean none, of CPU time per request over 0 levels\n\
         \x20 Linux saturated unpaced but not offered a rate, by number of connections: 64\n\
         \x20 requirement, at least 2x at every number of connections at which Linux is saturated: not met\n\
         http, unpaced\n\
         \x20 connections  requests/s CPU µs  busy client  reference   requests/s  busy  least CPU   CPU µs  multiple by   counts CPU ×\n\
         \x20          64      900000   1.00  0.83   7.80  linux           450000  0.94  linux         2.00      2.00 CPU  yes     2.00\n\
         \x20 unpaced aggregate: 2.00x, the geometric mean of the multiples, by rate or, where the client is the limit, by CPU time, over the 1 of 1 levels whose Linux reference is at least 90% busy\n\
         \x20 CPU aggregate: 2.00x, the geometric mean over all 1 levels\n\
         \x20 not compared, lacking a guest or a metric, by number of connections: 128\n\
         echo, unpaced\n\
         \x20 connections  requests/s CPU µs  busy client  reference   requests/s  busy  least CPU   CPU µs  multiple by   counts CPU ×\n\
         \x20           1       45000   1.60  0.07      -  linux            46000  0.24  linux         4.80      0.98 rate no      3.00\n\
         \x20 unpaced aggregate: none, the geometric mean of the multiples, by rate or, where the client is the limit, by CPU time, over the 0 of 1 levels whose Linux reference is at least 90% busy\n\
         \x20 CPU aggregate: 3.00x, the geometric mean over all 1 levels\n"
    );
    let two = compare(&run(rows), "base-kernel", 64, 2).to_string();
    assert!(
        two.starts_with("base-kernel against Linux: c4a-standard-1 server of 2 CPUs,"),
        "{two}"
    );
}

const OFFERED: &str = r#"
    {"guest": "base-kernel", "test": "http-offered", "case": "64", "offered_requests_per_second": 400000.0, "requests_per_second": 399000.0, "busy_cpus": 0.4, "cpu_us": 1.0},
    {"guest": "linux", "test": "http-offered", "case": "64", "offered_requests_per_second": 400000.0, "requests_per_second": 399500.0, "busy_cpus": 0.85, "cpu_us": 2.1},
    {"guest": "linux-tuned", "test": "http-offered", "case": "64", "offered_requests_per_second": 400000.0, "requests_per_second": 380000.0, "busy_cpus": 0.95, "cpu_us": 2.4},
    {"guest": "base-kernel", "test": "http-offered", "case": "128", "offered_requests_per_second": 390000.0, "requests_per_second": 390000.0, "busy_cpus": 0.4, "cpu_us": 0.8},
    {"guest": "linux", "test": "http-offered", "case": "128", "offered_requests_per_second": 390000.0, "requests_per_second": 390000.0, "busy_cpus": 0.8, "cpu_us": 2.0},
    {"guest": "linux-tokio", "test": "http-offered", "case": "128", "offered_requests_per_second": 390000.0, "requests_per_second": 390000.0, "busy_cpus": 0.8, "cpu_us": 2.4},
    {"guest": "linux", "test": "http-offered", "case": "1", "offered_requests_per_second": 30000.0, "requests_per_second": 30000.0, "busy_cpus": 0.2, "cpu_us": 5.0},
    {"guest": "base-kernel", "test": "http-offered", "case": "2", "requests_per_second": 30000.0, "busy_cpus": 0.1, "cpu_us": 2.0},
    {"guest": "base-kernel", "test": "http-offered", "case": "4", "offered_requests_per_second": 30000.0, "requests_per_second": 30000.0, "cpu_us": 2.0},
    {"guest": "base-kernel", "test": "http-offered", "case": "8", "offered_requests_per_second": 30000.0, "requests_per_second": 20000.0, "busy_cpus": 0.1, "cpu_us": 2.0},
    {"guest": "linux", "test": "http-offered", "case": "8", "offered_requests_per_second": 30000.0, "requests_per_second": 30000.0, "busy_cpus": 0.2, "cpu_us": 5.0},
    {"guest": "base-kernel", "test": "http-offered", "case": "16", "offered_requests_per_second": 30000.0, "requests_per_second": 30000.0, "busy_cpus": 0.1, "cpu_us": 2.0},
    {"guest": "linux", "test": "http-offered", "case": "16", "requests_per_second": 30000.0, "busy_cpus": 0.2, "cpu_us": 5.0},
    {"guest": "base-kernel", "test": "http-offered", "case": "32", "offered_requests_per_second": 30000.0, "requests_per_second": 30000.0, "busy_cpus": 0.1, "cpu_us": 2.0},
    {"guest": "linux", "test": "http-offered", "case": "32", "offered_requests_per_second": 31000.0, "requests_per_second": 30000.0, "busy_cpus": 0.2, "cpu_us": 5.0},
    {"guest": "base-kernel", "test": "http-offered", "case": "256", "offered_requests_per_second": 300000.0, "requests_per_second": 300000.0, "busy_cpus": 0.3, "cpu_us": 0.8},
    {"guest": "linux", "test": "http-offered", "case": "256", "offered_requests_per_second": 300000.0, "requests_per_second": 300000.0, "busy_cpus": 0.8},
    {"guest": "base-kernel", "test": "http-offered", "case": "512", "offered_requests_per_second": 300000.0, "requests_per_second": 300000.0, "busy_cpus": 0.3, "cpu_us": 0.8},
    {"guest": "linux", "test": "http-offered", "case": "512", "offered_requests_per_second": 300000.0, "requests_per_second": 200000.0, "busy_cpus": 1.0, "cpu_us": 3.0},
    {"guest": "base-kernel", "test": "http-offered", "case": "1024", "offered_requests_per_second": 300000.0, "requests_per_second": 300000.0, "busy_cpus": 0.3, "cpu_us": 0.8}
"#;

#[test]
fn compares_cpu_time_per_request_where_every_guest_was_offered_the_same_rate() {
    let sweep = compare(&run(OFFERED), "base-kernel", 64, 1);
    assert!(sweep.tests.is_empty());
    assert_eq!(sweep.equal_load.len(), 1);
    let http = &sweep.equal_load[0];
    assert_eq!(http.test, "http-offered");
    let compared: Vec<u32> = http.levels.iter().map(|level| level.connections).collect();
    assert_eq!(compared, [64, 128]);
    // Each level not compared says why.
    let reasons: Vec<(u32, Reason)> = http
        .not_compared
        .iter()
        .map(|level| (level.connections, level.reason))
        .collect();
    assert_eq!(
        reasons,
        [
            // Without base-kernel, its offered rate, or a metric of it.
            (1, Reason::Unmeasured),
            (2, Reason::Unmeasured),
            (4, Reason::Unmeasured),
            // base-kernel behind the offered rate, which the requirement counts as a violation.
            (8, Reason::Behind),
            // A Linux guest's offered rate missing, or unequal, or a metric of it missing.
            (16, Reason::Incomplete),
            (32, Reason::UnequalRates),
            (256, Reason::Incomplete),
            // Every Linux guest behind.
            (512, Reason::LinuxBehind),
            // No Linux guest.
            (1024, Reason::Incomplete),
        ]
    );
    assert!(http.not_offered.is_empty());
    // base-kernel behind its offered rate fails the requirement, whatever the least multiple.
    assert!(!http.holds);
    // A Linux guest behind the offered rate is named and left out; of those that kept up, the least CPU time per request is compared.
    let behind = &http.levels[0];
    assert_eq!(
        (behind.least.as_str(), behind.behind.clone()),
        ("linux", vec!["linux-tuned".to_owned()])
    );
    assert_eq!(
        (
            behind.offered_requests_per_second,
            behind.requests_per_second,
            behind.multiple
        ),
        (400000.0, 399000.0, 2.1)
    );
    let kept = &http.levels[1];
    assert!(kept.behind.is_empty());
    assert_eq!((kept.least.as_str(), kept.multiple), ("linux", 2.5));
    assert_eq!(
        (http.minimum, http.geometric_mean),
        (Some(2.1), Some((2.1f64 * 2.5).sqrt()))
    );
}

#[test]
fn shows_each_level_at_equal_load() {
    let text = compare(&run(OFFERED), "base-kernel", 64, 1).to_string();
    assert_eq!(
        text,
        "base-kernel against Linux: c4a-standard-1 server of 1 CPU, c4a-standard-8 client; medians of each guest's rounds\n\
         http-offered, each guest offered the same rate\n\
         \x20 connections   offered/s requests/s CPU µs  busy  least CPU   CPU µs  multiple  behind\n\
         \x20          64      400000     399000   1.00  0.40  linux         2.10      2.10  linux-tuned\n\
         \x20         128      390000     390000   0.80  0.40  linux         2.00      2.50  -\n\
         \x20 at equal load: least 2.10x, geometric mean 2.29x, of CPU time per request over 2 levels\n\
         \x20 not compared, by number of connections: 1, base-kernel not measured; 2, base-kernel not measured; 4, base-kernel not measured; 8, base-kernel fell behind the offered rate; 16, lacking a Linux guest or a metric; 32, offered unequal rates; 256, lacking a Linux guest or a metric; 512, every Linux guest fell behind the offered rate; 1024, lacking a Linux guest or a metric\n\
         \x20 requirement, at least 2x at every number of connections at which Linux is saturated: not assessed: this run has no unpaced measurement of http, so which numbers of connections Linux saturates is unknown\n"
    );
}

/// An unpaced measurement of HTTP at which Linux is not saturated: so that a run of offered rates alone is assessed, adding no number of connections that should have been offered one.
const UNPACED: &str = r#"{"guest": "linux", "test": "http", "case": "1", "requests_per_second": 39000.0, "busy_cpus": 0.2, "cpu_us": 5.0}"#;

#[test]
fn does_not_assess_the_requirement_without_an_unpaced_measurement_of_the_workload() {
    // The levels at equal load are compared and shown, but which of them Linux saturates, and which it saturates that were not offered a rate, is unknown.
    let rows: Vec<&str> = OFFERED
        .lines()
        .filter(|line| line.contains(r#""case": "128""#))
        .map(|line| line.trim().trim_end_matches(','))
        .collect();
    let offered = compare(&run(&rows.join(",")), "base-kernel", 64, 1);
    let http = &offered.equal_load[0];
    assert_eq!((http.levels.len(), http.minimum), (1, Some(2.5)));
    assert!(!http.assessed && !http.holds);
    // Unpaced echo does not assess HTTP.
    let echo = r#"{"guest": "linux", "test": "echo", "case": "1x64", "requests_per_second": 46000.0, "busy_cpus": 0.24, "cpu_us": 4.8}"#;
    let mut rows = rows;
    rows.push(echo);
    let http = &compare(&run(&rows.join(",")), "base-kernel", 64, 1).equal_load[0];
    assert!(!http.assessed && !http.holds);
    rows.push(UNPACED);
    let http = &compare(&run(&rows.join(",")), "base-kernel", 64, 1).equal_load[0];
    assert!(http.assessed && http.holds);
}

#[test]
fn lists_nothing_as_not_compared_when_every_level_at_equal_load_is() {
    let rows: Vec<&str> = OFFERED
        .lines()
        .filter(|line| line.contains(r#""case": "128""#))
        .map(|line| line.trim().trim_end_matches(','))
        .chain([UNPACED])
        .collect();
    let sweep = compare(&run(&rows.join(",")), "base-kernel", 64, 1);
    assert!(sweep.equal_load[0].holds);
    let text = sweep.to_string();
    assert!(
        text.contains("of CPU time per request over 1 levels\n  requirement, at least 2x at every number of connections at which Linux is saturated: met\n"),
        "{text}"
    );
}

#[test]
fn offers_a_share_of_the_slowest_linux_guest_where_linux_is_saturated() {
    // From the Linux guests alone: at one connection Linux is not saturated, at 512 there is none, and from 1024 base-kernel's measurements are incomplete or missing, which does not matter; of echo, none is saturated.
    let lines = offered(&run(ROWS), 64, 1).unwrap().to_string();
    assert_eq!(
        lines,
        "http 64 405000\nhttp 128 396000\nhttp 256 360000\nhttp 1024 333000\nhttp 2048 324000\nhttp 4096 315000\nhttp 8192 306000\nhttp 16384 297000\n"
    );
    // The share is of the slowest Linux guest's rate where Linux, by its reference, is saturated; a Linux guest lacking its busy CPUs leaves its level out.
    let rows = r#"
        {"guest": "linux-tuned", "test": "echo", "case": "64x64", "requests_per_second": 480000.0, "busy_cpus": 0.99},
        {"guest": "linux", "test": "echo", "case": "64x64", "requests_per_second": 420000.0, "busy_cpus": 0.96},
        {"guest": "linux-tuned", "test": "echo", "case": "128x64", "requests_per_second": 470000.0, "busy_cpus": 0.99},
        {"guest": "linux", "test": "echo", "case": "128x64", "requests_per_second": 410000.0},
        {"guest": "linux-tuned", "test": "echo", "case": "256x64", "requests_per_second": 430000.0, "busy_cpus": 0.99},
        {"guest": "linux", "test": "echo", "case": "256x64", "busy_cpus": 0.96}
    "#;
    let offered = offered(&run(rows), 64, 1).unwrap();
    assert_eq!(offered.to_string(), "echo 64 378000\n");
    let error = super::offered(&run(r#"{"guest": "linux", "test": "http", "case": "1", "requests_per_second": 39000.0, "busy_cpus": 0.2}"#), 64, 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("no rate to offer"), "{error}");
}

#[test]
fn names_each_saturated_number_of_connections_not_offered_a_rate() {
    let sweep = compare(&run(&format!("{ROWS},{OFFERED}")), "base-kernel", 64, 1);
    assert_eq!(sweep.equal_load[0].not_offered, [2048, 4096, 8192, 16384]);
    assert!(!sweep.equal_load[0].holds);
}

#[test]
fn says_base_kernel_fell_behind_whatever_the_linux_guests_lack() {
    let rows = r#"
        {"guest": "base-kernel", "test": "echo-offered", "case": "64x64", "offered_requests_per_second": 300000.0, "requests_per_second": 200000.0, "busy_cpus": 0.9, "cpu_us": 3.0},
        {"guest": "linux", "test": "echo-offered", "case": "64x64", "requests_per_second": 300000.0},
        {"guest": "base-kernel", "test": "echo-offered", "case": "128x64", "offered_requests_per_second": 300000.0, "requests_per_second": 300000.0, "busy_cpus": 0.3, "cpu_us": 1.5},
        {"guest": "linux", "test": "echo-offered", "case": "128x64", "offered_requests_per_second": 300000.0, "requests_per_second": 300000.0, "busy_cpus": 0.8, "cpu_us": 2.4}
    "#;
    let echo = &compare(&run(rows), "base-kernel", 64, 1).equal_load[0];
    assert_eq!(echo.not_compared[0].reason, Reason::Behind);
    // A multiple below two fails the requirement too.
    assert!((echo.minimum.unwrap() - 1.6).abs() < 1e-12);
    assert!(!echo.holds);
}

#[test]
fn says_the_client_fell_behind_where_a_majority_of_the_rounds_say_so() {
    // Each round's client_behind, as gcp_bench.sh records it: short of 98% of the offered rate, the server's busy CPUs below 90% of its CPUs, and fewer than half the connections with a request in flight, its rate achieved times its median latency.
    let rows = r#"
        {"guest": "base-kernel", "test": "http-offered", "case": "128", "offered_requests_per_second": 365503.0, "requests_per_second": 290000.0, "p50_us": 100.0, "busy_cpus": 0.3, "cpu_us": 1.03, "in_flight": 29.0, "client_behind": true},
        {"guest": "base-kernel", "test": "http-offered", "case": "128", "offered_requests_per_second": 365503.0, "requests_per_second": 291000.0, "p50_us": 100.0, "busy_cpus": 0.3, "cpu_us": 1.04, "in_flight": 29.1, "client_behind": true},
        {"guest": "base-kernel", "test": "http-offered", "case": "128", "offered_requests_per_second": 365503.0, "requests_per_second": 292000.0, "p50_us": 380.0, "busy_cpus": 0.3, "cpu_us": 1.05, "in_flight": 111.0, "client_behind": false},
        {"guest": "base-kernel", "test": "http-offered", "case": "128", "error": "garbled"},
        {"guest": "linux", "test": "http-offered", "case": "128", "offered_requests_per_second": 365503.0, "requests_per_second": 365000.0, "busy_cpus": 0.8, "cpu_us": 2.2},
        {"guest": "base-kernel", "test": "http-offered", "case": "256", "offered_requests_per_second": 333192.0, "requests_per_second": 290000.0, "p50_us": 100.0, "busy_cpus": 0.3, "cpu_us": 1.03, "in_flight": 29.0, "client_behind": true},
        {"guest": "base-kernel", "test": "http-offered", "case": "256", "offered_requests_per_second": 333192.0, "requests_per_second": 290000.0, "p50_us": 500.0, "busy_cpus": 0.3, "cpu_us": 1.03, "in_flight": 145.0, "client_behind": false},
        {"guest": "linux", "test": "http-offered", "case": "256", "offered_requests_per_second": 333192.0, "requests_per_second": 333000.0, "busy_cpus": 0.8, "cpu_us": 2.4},
        {"guest": "base-kernel", "test": "http-offered", "case": "32", "offered_requests_per_second": 369501.0, "requests_per_second": 351000.0, "p50_us": 195.0, "busy_cpus": 0.85, "cpu_us": 2.4, "in_flight": 68.4, "client_behind": false},
        {"guest": "base-kernel", "test": "http-offered", "case": "32", "offered_requests_per_second": 369501.0, "requests_per_second": 352000.0, "p50_us": 268.0, "busy_cpus": 0.87, "cpu_us": 2.4, "in_flight": 94.3, "client_behind": false},
        {"guest": "linux", "test": "http-offered", "case": "32", "offered_requests_per_second": 369501.0, "requests_per_second": 369000.0, "busy_cpus": 0.9, "cpu_us": 2.5},
        {"guest": "base-kernel", "test": "http-offered", "case": "512", "offered_requests_per_second": 306560.0, "requests_per_second": 306500.0, "p50_us": 60.0, "busy_cpus": 0.3, "cpu_us": 1.0, "in_flight": 18.4, "client_behind": false},
        {"guest": "linux", "test": "http-offered", "case": "512", "offered_requests_per_second": 306560.0, "requests_per_second": 306500.0, "busy_cpus": 0.8, "cpu_us": 2.6}
    "#;
    let sweep = compare(&run(rows), "base-kernel", 64, 1);
    let http = &sweep.equal_load[0];
    let reasons: Vec<(u32, Reason)> = http
        .not_compared
        .iter()
        .map(|level| (level.connections, level.reason))
        .collect();
    // Two of the three measured rounds say the client fell behind, the failed one left out; one of two is no majority; and where every connection was busy, the server limited by each connection's latency rather than idle under a slow client, none do.
    assert_eq!(
        reasons,
        [
            (32, Reason::Behind),
            (128, Reason::ClientBehind),
            (256, Reason::Behind)
        ]
    );
    // The requirement is still not shown to hold, whatever the multiple where compared.
    assert_eq!(http.minimum, Some(2.6));
    assert!(!http.holds);
    let only: Vec<&str> = rows
        .lines()
        .filter(|line| line.contains(r#""case": "128""#) || line.contains(r#""case": "512""#))
        .map(|line| line.trim().trim_end_matches(','))
        .collect();
    let client = compare(&run(&only.join(",")), "base-kernel", 64, 1);
    assert!(!client.equal_load[0].holds);
    // A level lacking a Linux guest does not count against the requirement, as the client's falling behind does.
    let unopposed = only
        .iter()
        .filter(|line| line.contains(r#""case": "512""#))
        .map(|line| line.replace(r#""case": "512""#, r#""case": "1024""#))
        .filter(|line| line.contains("base-kernel"));
    let lines: Vec<String> = only
        .iter()
        .filter(|line| line.contains(r#""case": "512""#))
        .map(|line| (*line).to_owned())
        .chain(unopposed)
        .chain([UNPACED.to_owned()])
        .collect();
    let incomplete = &compare(&run(&lines.join(",")), "base-kernel", 64, 1).equal_load[0];
    assert_eq!(incomplete.not_compared[0].reason, Reason::Incomplete);
    assert!(incomplete.holds);
    let text = sweep.to_string();
    assert!(
        text.contains("  not compared, by number of connections: 32, base-kernel fell behind the offered rate; 128, the client fell behind the offered rate; 256, base-kernel fell behind the offered rate\n"),
        "{text}"
    );
}
