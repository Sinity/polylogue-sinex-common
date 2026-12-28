//! Which publicly visible trees need a separate compiler invocation.
//! Work against the staged objects, never the controller's working tree.
use super::{Command, Path, output};

#[derive(PartialEq)]
pub(super) enum Change {
    Reuse,
    Select,
    Embedded,
}

/// Only repository prose and hosted workflows have a non-build contract.
/// Keep includes (including test-only and multiline ones) and build scripts
/// conservative. A test opening a directory at runtime still runs in the gate.
pub(super) fn changed(root: &Path, parent: &str, sha: &str) -> Result<Change, String> {
    let files = output(Command::new("git").current_dir(root).args([
        "diff",
        "--name-only",
        "--no-renames",
        "-z",
        parent,
        sha,
        "--",
    ]))?;
    let mut names = Vec::new();
    for file in files.split_terminator('\0') {
        if !(file.ends_with(".md") && !file.contains('/')
            || file.starts_with("docs/") && file.ends_with(".md")
            || file.starts_with(".github/workflows/")
                && (file.ends_with(".yml") || file.ends_with(".yaml")))
        {
            return Ok(Change::Select);
        }
        // The closing quote distinguishes a literal from e.g. a doc link.
        let name = file.rsplit('/').next().unwrap_or(file);
        names.push(format!("{name}\""));
    }
    if names.is_empty() {
        return Ok(Change::Reuse);
    }
    // A reference in a source that can embed a file is enough. Never infer
    // absence from a failed search. Dynamic readers must declare the directory
    // in the build script or keep their data outside these prose directories.
    let grep = |args: &[&str], paths: &[&str]| -> Result<Vec<u8>, String> {
        let run = Command::new("git")
            .current_dir(root)
            .args(["grep", "-lz"])
            .args(args)
            .args([sha, "--"])
            .args(paths)
            .output()
            .map_err(|e| e.to_string())?;
        match run.status.code() {
            Some(0 | 1) => Ok(run.stdout),
            _ => Err(format!(
                "git grep {sha}: {}",
                String::from_utf8_lossy(&run.stderr)
            )),
        }
    };
    let scripts = grep(&["-E", r"docs|\.github|\.md"], &["build.rs", "*/build.rs"])?;
    let directories = grep(
        &[
            "-E",
            r"include_dir[[:space:]]*!|derive[[:space:]]*\([^)]*RustEmbed",
        ],
        &["*.rs"],
    )?;
    if !scripts.is_empty() || !directories.is_empty() {
        return Ok(Change::Embedded);
    }
    let mut args = vec!["-F"];
    args.extend(names.iter().flat_map(|name| ["-e", name.as_str()]));
    let references = grep(&args, &["*.rs"])?;
    if !references.is_empty() {
        let embeds = grep(&["-F", "include"], &["*.rs"])?;
        if references
            .split(|&b| b == 0)
            .any(|file| !file.is_empty() && embeds.split(|&b| b == 0).any(|source| source == file))
        {
            return Ok(Change::Embedded);
        }
    }
    Ok(Change::Reuse)
}

/// For each squash, the tree whose compiler result applies. The base covers
/// leading prose, the signed combined gate covers the final run of equal inputs.
pub(super) fn coverage<'a>(
    root: &Path,
    base: &'a str,
    staged: &[&'a str],
) -> Result<Vec<&'a str>, String> {
    let Some(&tip) = staged.last() else {
        return Err("empty batch".into());
    };
    if staged.len() == 1 {
        return Ok(vec![tip]);
    }
    let mut parent = base;
    let mut basis = base;
    let mut result = Vec::new();
    for &sha in staged {
        if changed(root, parent, sha)? != Change::Reuse {
            basis = sha;
        }
        result.push(basis);
        parent = sha;
    }
    for entry in result.iter_mut().rev().take_while(|entry| **entry == basis) {
        *entry = tip;
    }
    Ok(result)
}
