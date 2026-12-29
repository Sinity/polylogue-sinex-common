#[cfg(feature = "runner")]
use std::path::Path;
use std::{env, ffi::OsStr, process::Command};

/// A child Cargo command without the calling package's metadata.
///
/// Cargo sets package context for the child itself. Inheriting the xtask's
/// context can invalidate build scripts that track those variables when two
/// checkouts share a target directory. Toolchain, target, compiler and job
/// configuration remain inherited; callers may add explicit overrides.
pub fn cargo_command() -> Command {
    let mut command = Command::new("cargo");
    remove_package_context(&mut command);
    command
}

/// `cargo metadata --format-version 1` with `arguments`, run in `directory`.
#[cfg(feature = "runner")]
pub fn cargo_metadata(
    directory: &Path,
    arguments: &[impl AsRef<OsStr>],
) -> Result<serde_json::Value, String> {
    let output = cargo_command()
        .args(["metadata", "--format-version", "1"])
        .args(arguments)
        .current_dir(directory)
        .output()
        .map_err(|error| format!("cargo metadata: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata in {}: {}",
            directory.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| format!("cargo metadata: {error}"))
}

/// How to call this workspace's xtask from any shell in the checkout. Its
/// tools come from the development shell, which direnv loads for a caller
/// outside it.
#[cfg(feature = "runner")]
pub(crate) fn xtask(root: &Path) -> &'static str {
    let direnv = root.join(".envrc").exists()
        && env::var_os("PATH")
            .is_some_and(|path| env::split_paths(&path).any(|dir| dir.join("direnv").is_file()));
    if direnv {
        "direnv exec . cargo xtask"
    } else {
        "cargo xtask"
    }
}

fn remove_package_context(command: &mut Command) {
    for (key, _) in env::vars_os() {
        if is_package_context(&key) {
            command.env_remove(key);
        }
    }
}

fn is_package_context(key: &OsStr) -> bool {
    key == "CARGO_MANIFEST_DIR"
        || key == "CARGO_MANIFEST_PATH"
        || key.as_encoded_bytes().starts_with(b"CARGO_PKG_")
}

#[cfg(test)]
mod tests;
