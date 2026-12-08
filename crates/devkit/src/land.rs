//! `land`: merge one pull request once its checks are green on a current
//! base, or run the landing queue. The script (`land.sh`) holds the rules;
//! this module runs it with bash in the checkout's root.
use std::{os::unix::process::CommandExt, path::Path, process::Command};

const SCRIPT: &str = include_str!("land.sh");

/// Replaces this process with the landing script. Returns only when bash
/// could not be started.
pub fn exec(root: &Path, arguments: &[String]) -> std::io::Error {
    Command::new("bash")
        .arg("-c")
        .arg(SCRIPT)
        .arg("land")
        .args(arguments)
        .current_dir(root)
        .exec()
}
