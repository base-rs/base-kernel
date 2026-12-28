// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

mod cloud;

fn main() -> std::process::ExitCode {
    bake::main()
}

#[path = "bake_generated_tasks/mod.rs"]
mod bake_generated_tasks;
