// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! On the host, the loader only says what it is.

#[test]
fn says_it_is_a_uefi_program() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_base-kernel-boot"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("a UEFI program")
    );
}
