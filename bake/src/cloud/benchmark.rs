// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Summaries of `cloud/gcp_bench.sh`'s runs, from the results each writes (`target/cloud/gcp-bench/NAME.json`). They belong to that driver, which boots a server and a client in the cloud each round, as `base-benchmark` cannot yet, and go with it once `base-benchmark` can run the cloud benchmark itself.

mod medians;
mod run;
mod sweep;

use medians::{Summary, summarize};
use run::Run;
use sweep::{Offered, Sweep};

use bake::{Context, Result};
use std::path::PathBuf;

/// The server a run's results were measured on, where its machine type does not say.
#[derive(bake::Options)]
pub struct Server {
    #[bake(
        help = "The server's CPUs, where its machine type's name does not name them, as `c4a-standard-1` ends in one and `n2-custom-4-16384` names four."
    )]
    server_cpus: Option<u32>,
}

/// Summarize a run of `cloud/gcp_bench.sh`: each guest's median, minimum and maximum of every measurement over its rounds, as pull requests report them.
#[bake::task(text)]
pub fn medians(
    context: &mut Context,
    #[bake(
        help = "The run's results, `cloud/gcp-bench/NAME.json` in the target directory it was built with, relative to the project root, as `cloud/gcp_bench.sh` names it when it finishes."
    )]
    results: PathBuf,
    #[bake(help = "Summarize only this test, such as `http` or `echo`; repeat for more than one.")]
    test: Vec<String>,
    #[bake(
        help = "Summarize only this case, such as `64` connections of HTTP or `256x64`, 256 connections of 64-byte echo; repeat for more than one."
    )]
    case: Vec<String>,
) -> Result<Summary> {
    let run = Run::read(&context.root().join(results))?;
    Ok(summarize(&run, &test, &case))
}

/// Compare base-kernel with Linux at each number of connections of a concurrency sweep, HTTP and 64-byte echo: at equal load, by CPU time per request where `--offered` offered each guest the same rate, with the least multiple and their geometric mean; and unpaced, with the geometric mean of the multiples where the Linux reference is at least 90% busy, and of the CPU time ratios at every number.
#[bake::task(text)]
pub fn sweep(
    context: &mut Context,
    #[bake(
        help = "The run's results, `cloud/gcp-bench/NAME.json` in the target directory it was built with, relative to the project root, as `cloud/gcp_bench.sh` names it when it finishes."
    )]
    results: PathBuf,
    #[bake(flatten)] server: Server,
) -> Result<Sweep> {
    let run = Run::read(&context.root().join(results))?;
    let server_cpus = sweep::server_cpus(&run.server, server.server_cpus)?;
    Ok(sweep::compare(&run, "base-kernel", 64, server_cpus))
}

/// The rates for `cloud/gcp_bench.sh --offered FILE`, from a sweep's unpaced measurements of the Linux guests: at each number of connections whose Linux reference was at least 90% busy, 90% of the rate of the Linux guest serving the least there, so that every guest can serve it below its limit. It fails where there is none.
#[bake::task(text)]
pub fn offered(
    context: &mut Context,
    #[bake(
        help = "The sweep's results, `cloud/gcp-bench/NAME.json` in the target directory it was built with, relative to the project root, as `cloud/gcp_bench.sh` names it when it finishes."
    )]
    results: PathBuf,
    #[bake(flatten)] server: Server,
) -> Result<Offered> {
    let run = Run::read(&context.root().join(results))?;
    let server_cpus = sweep::server_cpus(&run.server, server.server_cpus)?;
    sweep::offered(&run, 64, server_cpus)
}

#[cfg(test)]
mod tests {
    #[test]
    fn summarizes_a_run_relative_to_the_project_root() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("run.json"),
            r#"{"server": "c4a-standard-1", "client": "c4a-standard-8", "rows": [
                {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 880000.0, "p50_us": 69.0, "p99_us": 115.0},
                {"guest": "base-kernel", "test": "echo", "case": "1x64", "requests_per_second": 44000.0, "p50_us": 23.0, "p99_us": 26.0}
            ]}"#,
        )
        .unwrap();
        let mut context = bake::Registry::discover()
            .unwrap()
            .context(directory.path());
        let summary = context
            .call("cloud:benchmark:medians", &["run.json", "--test", "http"])
            .unwrap();
        assert_eq!(summary["server"], "c4a-standard-1");
        assert_eq!(summary["measurements"].as_array().unwrap().len(), 1);
        let guest = &summary["measurements"][0]["guests"][0];
        assert_eq!(
            (guest["guest"].as_str(), guest["rounds"].as_u64()),
            (Some("base-kernel"), Some(1))
        );
        assert_eq!(guest["metrics"][0]["metric"], "requests_per_second");
        assert_eq!(guest["metrics"][0]["median"], 880000.0);
        let missing = context
            .call("cloud:benchmark:medians", &["missing.json"])
            .unwrap_err();
        assert!(
            format!("{missing:?}").contains("missing.json"),
            "{missing:?}"
        );
    }

    #[test]
    fn compares_a_sweep_on_the_cpus_its_machine_type_names_or_those_given() {
        let directory = tempfile::tempdir().unwrap();
        let rows = r#"[
            {"guest": "base-kernel", "test": "http", "case": "64", "requests_per_second": 900000.0, "busy_cpus": 0.83, "cpu_us": 0.91},
            {"guest": "linux", "test": "http", "case": "64", "requests_per_second": 450000.0, "busy_cpus": 0.94, "cpu_us": 2.1}
        ]"#;
        for (name, server) in [("run.json", "c4a-standard-1"), ("custom.json", "custom")] {
            std::fs::write(
                directory.path().join(name),
                format!(r#"{{"server": "{server}", "client": "c4a-standard-8", "rows": {rows}}}"#),
            )
            .unwrap();
        }
        let mut context = bake::Registry::discover()
            .unwrap()
            .context(directory.path());
        let sweep = context
            .call("cloud:benchmark:sweep", &["run.json"])
            .unwrap();
        assert_eq!(sweep["server_cpus"], 1);
        assert_eq!(sweep["tests"][0]["levels"][0]["multiple"], 2.0);
        assert_eq!(sweep["tests"][0]["unpaced_levels"], 1);
        let given = context
            .call(
                "cloud:benchmark:sweep",
                &["custom.json", "--server-cpus", "2"],
            )
            .unwrap();
        assert_eq!(given["server_cpus"], 2);
        assert_eq!(given["tests"][0]["unpaced_levels"], 0);
        let unknown = context
            .call("cloud:benchmark:sweep", &["custom.json"])
            .unwrap_err();
        assert!(
            format!("{unknown:?}").contains("--server-cpus"),
            "{unknown:?}"
        );
        let missing = context
            .call("cloud:benchmark:sweep", &["missing.json"])
            .unwrap_err();
        assert!(
            format!("{missing:?}").contains("missing.json"),
            "{missing:?}"
        );
        let offered = context
            .call("cloud:benchmark:offered", &["run.json"])
            .unwrap();
        assert_eq!(offered["offers"][0]["requests_per_second"], 405000);
        for arguments in [&["custom.json"][..], &["missing.json"][..]] {
            assert!(context.call("cloud:benchmark:offered", arguments).is_err());
        }
    }
}
