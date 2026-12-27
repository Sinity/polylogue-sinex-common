//! `xtask doctor`: every requirement of a run is checked, and one that is
//! not met says what to do about it.
use crate::history::Store;
use serde_json::{Value, json};
use std::{
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

pub(super) struct Check {
    pub name: String,
    /// `Err` is what is wrong.
    pub result: Result<String, String>,
    pub remedy: &'static str,
    /// A run works without it, with less.
    pub optional: bool,
}

const SHELL: &str = "enter the development shell: nix develop, or direnv allow";

fn version(program: &str) -> Result<String, String> {
    let output = Command::new(program)
        .arg("--version")
        .output()
        .map_err(|error| format!("{program} does not start: {error}"))?;
    if !output.status.success() {
        return Err(format!("{program} --version: {}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned())
}

/// The compiler must be the one `rust-toolchain.toml` names, when it names
/// a release by number.
pub(super) fn pinned(toolchain: &str, rustc: &str) -> Result<String, String> {
    let channel = toolchain
        .lines()
        .find_map(|line| line.trim().strip_prefix("channel"))
        .and_then(|rest| rest.split('"').nth(1));
    match channel {
        Some(channel) if channel.starts_with(|c: char| c.is_ascii_digit()) => {
            let running = rustc.split(' ').nth(1).unwrap_or_default();
            if running == channel || running.starts_with(&format!("{channel}.")) {
                Ok(rustc.to_owned())
            } else {
                Err(format!(
                    "rust-toolchain.toml pins {channel}, but this is {rustc}"
                ))
            }
        }
        _ => Ok(rustc.to_owned()),
    }
}

fn free_space(directory: &Path) -> Result<String, String> {
    const WANTED_GIB: f64 = 5.0;
    let path = std::ffi::CString::new(directory.as_os_str().as_bytes())
        .map_err(|error| error.to_string())?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: the path is NUL-terminated and `stat` is a writable statvfs.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(format!(
            "{}: {}",
            directory.display(),
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: statvfs succeeded and filled the structure.
    let stat = unsafe { stat.assume_init() };
    let gib = stat.f_bavail as f64 * stat.f_frsize as f64 / f64::from(1 << 30);
    let text = format!("{gib:.1} GiB free at {}", directory.display());
    if gib < WANTED_GIB {
        Err(text)
    } else {
        Ok(text)
    }
}

fn checks(root: &Path) -> Vec<Check> {
    let mut checks = Vec::new();
    let mut check = |name: &str, result, remedy, optional| {
        checks.push(Check {
            name: name.to_owned(),
            result,
            remedy,
            optional,
        });
    };
    let toolchain = std::fs::read_to_string(root.join("rust-toolchain.toml")).unwrap_or_default();
    check(
        "rustc",
        version("rustc").and_then(|rustc| pinned(&toolchain, &rustc)),
        SHELL,
        false,
    );
    for program in ["cargo", "rustfmt", "cargo-nextest", "mold"] {
        check(program, version(program), SHELL, false);
    }
    let metadata = crate::cargo_metadata(root, &["--locked"]);
    let target = metadata
        .as_ref()
        .ok()
        .and_then(|metadata| metadata["target_directory"].as_str())
        .map(PathBuf::from);
    check(
        "locked dependencies",
        metadata.map(|_| "Cargo.lock matches the manifests".to_owned()),
        "cargo metadata names the package; refresh the lock with `cargo update --workspace`, or reach the registry with `cargo fetch --locked`",
        false,
    );
    // The first build creates the target directory.
    let volume = target
        .as_deref()
        .and_then(|target| target.ancestors().find(|path| path.exists()));
    if let Some(volume) = volume {
        check(
            "build space",
            free_space(volume),
            "free space on this filesystem, or set CARGO_TARGET_DIR to another one",
            false,
        );
    }
    let scratch = std::env::var_os("DEVKIT_SCRATCH").map_or_else(std::env::temp_dir, PathBuf::from);
    check(
        "test scratch",
        tempfile::NamedTempFile::new_in(&scratch)
            .map(|_| format!("{} is writable", scratch.display()))
            .map_err(|error| format!("{}: {error}", scratch.display())),
        "set TMPDIR to a writable directory",
        false,
    );
    let wrapper = std::env::var("RUSTC_WRAPPER").unwrap_or_default();
    check(
        "compiler cache",
        if wrapper.is_empty() {
            Err("RUSTC_WRAPPER is unset, so nothing is shared between checkouts".into())
        } else {
            version(&wrapper).map(|version| format!("{wrapper}: {version}"))
        },
        "builds work without it; the development shell sets it where a server runs",
        true,
    );
    check(
        "run history",
        Store::open()
            .map(|_| Store::path().display().to_string())
            .map_err(|error| format!("{}: {error}", Store::path().display())),
        "runs work without it but are not recorded; make the file writable or set XDG_STATE_HOME",
        true,
    );
    check(
        "shared crates",
        if crate::local_link::linked(root) {
            Err("linked to a local checkout, so Cargo.lock must not be committed".into())
        } else {
            Ok("as Cargo.lock pins them".into())
        },
        "cargo xtask unlink-common",
        true,
    );
    checks
}

pub(super) fn doctor(json: bool) -> ExitCode {
    let root = super::super::checkout_root();
    let checks = checks(&root);
    let ok = checks
        .iter()
        .all(|check| check.optional || check.result.is_ok());
    if json {
        let rows: Vec<Value> = checks
            .iter()
            .map(|check| {
                let (detail, remedy) = match &check.result {
                    Ok(detail) => (detail, None),
                    Err(problem) => (problem, Some(check.remedy)),
                };
                json!({"name": check.name, "ok": check.result.is_ok(), "optional": check.optional,
                    "detail": detail, "remedy": remedy})
            })
            .collect();
        println!("{}", json!({"ok": ok, "checks": rows}));
    } else {
        for check in &checks {
            match &check.result {
                Ok(detail) => println!("ok    {}: {detail}", check.name),
                Err(problem) => {
                    let mark = if check.optional { "note " } else { "FAIL " };
                    println!("{mark} {}: {problem}\n      {}", check.name, check.remedy);
                }
            }
        }
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
