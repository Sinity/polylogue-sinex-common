//! `link-common` and `unlink-common`: building a product against a local
//! checkout of polylogue-sinex-common through [`LocalLink`].
use crate::local_link::LocalLink;
use std::{
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
};

const REPOSITORY: &str = "https://github.com/Sinity/polylogue-sinex-common";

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

/// Runs `command` for the current workspace.
pub fn common_link(command: CommonLink) -> ExitCode {
    let result = workspace_root().and_then(|root| {
        let link = LocalLink {
            root: &root,
            repository: REPOSITORY,
        };
        match command {
            CommonLink::LinkCommon { checkout } => link_common(&link, checkout),
            CommonLink::UnlinkCommon => link.unlink().map(|linked| {
                println!(
                    "{}",
                    if linked {
                        "builds use the commit Cargo.lock pins again"
                    } else {
                        "polylogue-sinex-common was not linked"
                    }
                );
            }),
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn link_common(link: &LocalLink<'_>, checkout: Option<PathBuf>) -> Result<(), String> {
    let checkout = checkout
        .or_else(|| std::env::var_os("POLYLOGUE_SINEX_COMMON").map(PathBuf::from))
        .unwrap_or_else(|| link.root.join("../polylogue-sinex-common"));
    let names = link.link(&checkout)?;
    println!(
        "linked {} to {}; `cargo xtask unlink-common` returns to the commit Cargo.lock pins",
        names.join(", "),
        checkout.display(),
    );
    Ok(())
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
            .map_err(|e| format!("the workspace path is not valid UTF-8: {e}"))?
            .trim(),
    );
    manifest
        .parent()
        .map(Path::to_owned)
        .ok_or_else(|| format!("{} has no directory", manifest.display()))
}
