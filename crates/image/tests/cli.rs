// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The command line, run as a program.

use std::path::Path;
use std::process::Command;

fn run(arguments: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_base-kernel-image"))
        .args(arguments)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn builds_an_image() {
    let directory =
        std::env::temp_dir().join(format!("base-kernel-image-cli-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = |name: &str| directory.join(name).to_str().unwrap().to_owned();
    std::fs::write(path("loader"), b"loader").unwrap();
    std::fs::write(path("kernel"), b"kernel").unwrap();
    let (loader, kernel, disk) = (path("loader"), path("kernel"), path("disk.raw"));
    let arguments = ["--loader", &loader, "--kernel", &kernel, "--output", &disk];
    // As small as holds them, by default.
    assert_eq!(run(&arguments), (true, String::new()));
    assert_eq!(std::fs::metadata(&disk).unwrap().len() % (1 << 20), 0);
    let more = [&arguments[..], &["--command-line", "-- 1", "--size", "48"]].concat();
    assert_eq!(run(&more), (true, String::new()));
    assert_eq!(std::fs::metadata(&disk).unwrap().len(), 48 << 20);
    // Failures, each said.
    let failures: [(&[&str], &str); 8] = [
        (&[], "usage: base-kernel-image"),
        (&["--size"], "--size needs a value"),
        (&["--size", "lots"], "--size is in whole mebibytes"),
        (
            &[
                "--loader",
                &loader,
                "--kernel",
                &kernel,
                "--output",
                &disk,
                "--size",
                "18446744073709551615",
            ],
            "--size is too large",
        ),
        (&["--other"], "unknown argument --other"),
        (
            &[
                "--loader",
                &loader,
                "--kernel",
                "/nonexistent",
                "--output",
                &disk,
            ],
            "cannot read /nonexistent",
        ),
        (
            &[
                "--loader",
                "/nonexistent",
                "--kernel",
                &kernel,
                "--output",
                &disk,
            ],
            "cannot read /nonexistent",
        ),
        (
            &[
                "--loader", &loader, "--kernel", &kernel, "--output", &disk, "--size", "1",
            ],
            "cannot write",
        ),
    ];
    for (arguments, message) in failures {
        let (success, error) = run(arguments);
        assert!(
            !success && error.contains(message),
            "{arguments:?}: {error}"
        );
    }
    assert!(!Path::new(&directory.join("nothing")).exists());
    std::fs::remove_dir_all(&directory).unwrap();
}
