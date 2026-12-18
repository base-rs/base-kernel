// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! `base-kernel-image --loader LOADER --kernel KERNEL [--command-line LINE] [--size MIB] --output DISK`: write a disk image that boots KERNEL through UEFI with LOADER (`crates/boot`), of MIB mebibytes (64 by default), as `base_kernel_image` describes.

use std::process::ExitCode;

fn main() -> ExitCode {
    match run(std::env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("base-kernel-image: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut arguments: impl Iterator<Item = String>) -> Result<(), String> {
    let (mut loader, mut kernel, mut output) = (None, None, None);
    let mut command_line = String::new();
    let mut size = 64;
    const OPTIONS: [&str; 5] = [
        "--loader",
        "--kernel",
        "--output",
        "--command-line",
        "--size",
    ];
    while let Some(argument) = arguments.next() {
        if !OPTIONS.contains(&argument.as_str()) {
            return Err(format!("unknown argument {argument}"));
        }
        // Every option takes a value.
        let value = arguments
            .next()
            .ok_or(format!("{argument} needs a value"))?;
        match argument.as_str() {
            "--loader" => loader = Some(value),
            "--kernel" => kernel = Some(value),
            "--output" => output = Some(value),
            "--command-line" => command_line = value,
            _ => size = value.parse().map_err(|_| "--size is in whole mebibytes")?,
        }
    }
    let (Some(loader), Some(kernel), Some(output)) = (loader, kernel, output) else {
        return Err("usage: base-kernel-image --loader LOADER --kernel KERNEL [--command-line LINE] [--size MIB] --output DISK".into());
    };
    let read =
        |path: &str| std::fs::read(path).map_err(|error| format!("cannot read {path}: {error}"));
    let contents = base_kernel_image::Contents {
        loader: &read(&loader)?,
        kernel: &read(&kernel)?,
        command_line: &command_line,
    };
    let bytes = u64::checked_mul(size, 1 << 20).ok_or("--size is too large")?;
    base_kernel_image::write(output.as_ref(), &contents, bytes)
        .map_err(|error| format!("cannot write {output}: {error}"))
}
