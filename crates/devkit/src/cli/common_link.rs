//! `link-common` and `unlink-common`: building a product against a local
//! checkout of polylogue-sinex-common through [`LocalLink`].
use crate::local_link::LocalLink;
use std::{
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
};

const REPOSITORY: &str = "https://github.com/Sinity/polylogue-sinex-common";

/// The Cargo patch file present while the shared crates are linked,
/// relative to the workspace root.
pub const COMMON_PATCH_FILE: &str = ".cargo/local.toml";

/// The two commands a product's xtask flattens into its own clap enum.
#[derive(Debug, clap::Subcommand)]
pub enum CommonLink {
    /// Build against a local checkout of polylogue-sinex-common instead of
    /// the commit Cargo.lock pins.
    LinkCommon {
        /// The checkout; by default `$POLYLOGUE_SINEX_COMMON`, else
        /// `../polylogue-sinex-common`.
        checkout: Option<PathBuf>,
    },
    /// Return to the commit of polylogue-sinex-common that Cargo.lock pinned.
    UnlinkCommon,
}

/// Runs `command` for the current workspace. `extra_locks` are the
/// workspace-relative locks of further workspaces that use the shared
/// crates (such as `fuzz/Cargo.lock`); each is linked when it exists or a
/// link left its backup.
pub fn common_link(command: CommonLink, extra_locks: &[&str]) -> ExitCode {
    let result = workspace_root().and_then(|root| match command {
        CommonLink::LinkCommon { checkout } => link(&root, checkout, extra_locks),
        CommonLink::UnlinkCommon => unlink(&root, extra_locks),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn link(root: &Path, checkout: Option<PathBuf>, extra_locks: &[&str]) -> Result<(), String> {
    let checkout = checkout
        .or_else(|| std::env::var_os("POLYLOGUE_SINEX_COMMON").map(PathBuf::from))
        .unwrap_or_else(|| root.join("../polylogue-sinex-common"));
    let locks = locks(root, extra_locks);
    let names = with_link(root, &locks, |link| link.link(&checkout))?;
    println!(
        "linked {} to {}; run `cargo xtask unlink-common` before committing the workspace {}",
        names.join(", "),
        checkout.display(),
        if locks.len() == 1 { "lock" } else { "locks" },
    );
    Ok(())
}

fn unlink(root: &Path, extra_locks: &[&str]) -> Result<(), String> {
    let restored = with_link(root, &locks(root, extra_locks), |link| link.unlink())?;
    if restored.is_empty() {
        println!("polylogue-sinex-common was not linked");
    }
    for path in restored {
        println!(
            "restored {} as it was before linking",
            path.strip_prefix(root).unwrap_or(&path).display()
        );
    }
    Ok(())
}

/// Each lock with the backup that keeps its Git-pinned original: the
/// workspace's own `Cargo.lock`, then every extra lock that exists or has a
/// backup, backed up as `.cargo/common-link.<its directory>.lock`.
pub(crate) fn locks(root: &Path, extra_locks: &[&str]) -> Vec<(PathBuf, PathBuf)> {
    let mut locks = vec![(
        root.join("Cargo.lock"),
        root.join(".cargo/common-link.lock"),
    )];
    for extra in extra_locks {
        let directory = Path::new(extra)
            .parent()
            .map(|parent| {
                parent
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("-")
            })
            .unwrap_or_default();
        let lock = root.join(extra);
        let backup = root.join(format!(".cargo/common-link.{directory}.lock"));
        if lock.exists() || backup.exists() {
            locks.push((lock, backup));
        }
    }
    locks
}

fn with_link<T>(
    root: &Path,
    locks: &[(PathBuf, PathBuf)],
    operation: impl FnOnce(LocalLink<'_>) -> Result<T, String>,
) -> Result<T, String> {
    let patch = root.join(COMMON_PATCH_FILE);
    let locks: Vec<(&Path, &Path)> = locks
        .iter()
        .map(|(lock, backup)| (lock.as_path(), backup.as_path()))
        .collect();
    operation(LocalLink {
        repository: REPOSITORY,
        patch: &patch,
        locks: &locks,
    })
}

fn workspace_root() -> Result<PathBuf, String> {
    let output = crate::cargo_command()
        .args(["locate-project", "--workspace", "--message-format", "plain"])
        .stdout(Stdio::piped())
        .output()
        .map_err(|error| format!("cargo locate-project: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    let manifest = PathBuf::from(
        String::from_utf8(output.stdout)
            .map_err(|_cause| "the workspace path is not valid UTF-8".to_owned())?
            .trim(),
    );
    manifest
        .parent()
        .map(Path::to_owned)
        .ok_or_else(|| format!("{} has no directory", manifest.display()))
}
