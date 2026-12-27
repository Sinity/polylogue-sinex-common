//! Questions to the systemd user manager and the form of its answers.
//!
//! Which units a caller starts, their limits and lifetime, and what it does
//! when no manager answers stay with the caller.
use std::{collections::BTreeMap, process::Command};

/// The answer of `systemctl --user ARGS` without surrounding whitespace, or
/// why there is none: the command could not be started, or what it wrote to
/// standard error when it failed.
pub fn systemctl(args: &[&str]) -> Result<String, String> {
    ask(Command::new("systemctl"), args)
}

/// Fails when no user manager answers, as on a hosted runner.
pub fn available() -> Result<(), String> {
    systemctl(&["show-environment"]).map(drop)
}

/// The `Key=Value` lines `systemctl show` prints.
pub fn properties(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// A numeric property, or None for one the manager does not know: it shows
/// `[not set]` or the largest 64-bit value.
pub fn number(value: &str) -> Option<u64> {
    value.parse().ok().filter(|number| *number != u64::MAX)
}

fn ask(mut manager: Command, args: &[&str]) -> Result<String, String> {
    let out = manager
        .arg("--user")
        .args(args)
        .output()
        .map_err(|e| format!("systemctl: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let said = said.trim();
    Err(format!(
        "systemctl --user {}: {}",
        args.join(" "),
        if said.is_empty() {
            out.status.to_string()
        } else {
            said.to_owned()
        }
    ))
}

#[cfg(test)]
mod tests;
