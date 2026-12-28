// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Summaries of `cloud/gcp_bench.sh`'s runs, from the results each writes (`target/cloud/gcp-bench/NAME.json`). They belong to that driver, which boots a server and a client in the cloud each round, as `base-benchmark` cannot yet, and go with it once `base-benchmark` can run the cloud benchmark itself.

mod medians;
mod run;

use medians::{Summary, summarize};
use run::Run;

use bake::{Context, Result};
use std::path::PathBuf;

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
}
