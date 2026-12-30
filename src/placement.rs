// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The kernel parameter `placement=work-stealing|exclusive`, by which one image is booted with either of Native's task placements (`TaskPlacement`), in place of the one its program's options chose (`NativeExecutorOptions::placement`).

use base_scheduler_native::TaskPlacement;

/// The placement that the last `placement=` of the kernel parameters `words` names, with its name, if any of them is one; or, if a value is neither `work-stealing` nor `exclusive`, the message to fail with, wherever it comes: a value that cannot be parsed is a mistake to fix, though a later `placement=` would have overridden it.
pub(crate) fn parse<'a>(
    words: impl Iterator<Item = &'a [u8]>,
) -> Result<Option<(TaskPlacement, &'static str)>, String> {
    let mut placement = None;
    for value in words.filter_map(|word| word.strip_prefix(b"placement=")) {
        placement = Some(match value {
            b"work-stealing" => (TaskPlacement::WorkStealing, "work-stealing"),
            b"exclusive" => (TaskPlacement::Exclusive, "exclusive"),
            _ => {
                return Err(format!(
                    "cannot parse placement={}",
                    String::from_utf8_lossy(value)
                ));
            }
        });
    }
    Ok(placement)
}

#[cfg(test)]
mod tests;
