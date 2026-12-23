//! What is free on a disk.

use std::path::Path;
use std::process::{Command, Stdio};

/// Free bytes where `folder` is (`df`); None where it cannot be read.
pub fn free_bytes(folder: &Path) -> Option<u64> {
    let out = Command::new("df")
        .arg("-Pk")
        .arg(folder)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let free = text.lines().nth(1)?.split_whitespace().nth(3)?;
    free.parse::<u64>().ok()?.checked_mul(1024)
}
