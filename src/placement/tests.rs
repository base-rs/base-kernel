// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;

/// The placement the whitespace-separated `line` asks for.
fn parsed(line: &str) -> Result<Option<(TaskPlacement, &'static str)>, String> {
    parse(line.split_ascii_whitespace().map(str::as_bytes))
}

#[test]
fn without_placement_the_options_choose() {
    assert_eq!(parsed(""), Ok(None));
    assert_eq!(parsed("ip=10.0.0.2/24 idle=poll env=A=B"), Ok(None));
}

#[test]
fn each_placement_parses() {
    assert_eq!(
        parsed("placement=work-stealing"),
        Ok(Some((TaskPlacement::WorkStealing, "work-stealing")))
    );
    assert_eq!(
        parsed("ip=dhcp placement=exclusive idle=halt"),
        Ok(Some((TaskPlacement::Exclusive, "exclusive")))
    );
}

#[test]
fn the_last_placement_counts() {
    assert_eq!(
        parsed("placement=exclusive placement=work-stealing"),
        Ok(Some((TaskPlacement::WorkStealing, "work-stealing")))
    );
    assert_eq!(
        parsed("placement=work-stealing placement=exclusive"),
        Ok(Some((TaskPlacement::Exclusive, "exclusive")))
    );
}

#[test]
fn an_unknown_placement_fails() {
    assert_eq!(
        parsed("placement=bogus"),
        Err("cannot parse placement=bogus".to_string())
    );
    assert_eq!(
        parsed("placement="),
        Err("cannot parse placement=".to_string())
    );
    assert_eq!(
        parsed("placement=exclusive placement=Exclusive"),
        Err("cannot parse placement=Exclusive".to_string())
    );
    // Before a valid one too, which it would otherwise be overridden by.
    assert_eq!(
        parsed("placement=bogus placement=exclusive"),
        Err("cannot parse placement=bogus".to_string())
    );
}

#[test]
fn only_the_whole_prefix_names_a_placement() {
    assert_eq!(
        parsed("placement exclusive xplacement=bogus placements=bogus"),
        Ok(None)
    );
}
