// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use std::process::Command;

#[test]
fn executable_lists_discovered_tasks() {
    let output = Command::new(env!("CARGO_BIN_EXE_base-kernel-bake"))
        .arg("--list")
        .output()
        .expect("run Bake task executable");

    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).expect("task listing is UTF-8");
    assert!(output.contains("cargo:after_version_bump"));
}

#[test]
fn executable_reports_unknown_tasks_as_failure() {
    let output = Command::new(env!("CARGO_BIN_EXE_base-kernel-bake"))
        .arg("unknown-task")
        .output()
        .expect("run Bake task executable");

    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).expect("error output is UTF-8");
    assert!(error.contains("unknown task"), "{error}");
}

#[test]
fn executable_summarizes_a_cloud_benchmark_run_as_text() {
    let directory = tempfile::tempdir().expect("make a directory");
    let results = directory.path().join("run.json");
    std::fs::write(
        &results,
        r#"{"server": "c4a-standard-1", "client": "c4a-standard-8", "rows": [
            {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 880000.0, "p50_us": 69.0, "p99_us": 115.0}
        ]}"#,
    )
    .expect("write the run's results");
    let output = Command::new(env!("CARGO_BIN_EXE_base-kernel-bake"))
        .arg("cloud:benchmark:medians")
        .arg(&results)
        .output()
        .expect("run Bake task executable");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8(output.stdout).expect("summary is UTF-8");
    assert_eq!(
        output,
        "c4a-standard-1 server, c4a-standard-8 client: each guest's median [minimum, maximum] over its rounds\n\
         http 64: requests/s | p50 µs | p99 µs\n\
         \x20 base-kernel  1 round  880000 [880000, 880000] | 69 [69, 69] | 115 [115, 115]\n"
    );
}
