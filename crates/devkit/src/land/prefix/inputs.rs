//! Which publicly visible trees need a separate compiler invocation.
//! Work against the staged objects, never the controller's working tree.
use super::{Command, Path, output};

fn document(file: &str) -> bool {
    file.ends_with(".md") && (!file.contains('/') || file.starts_with("docs/"))
        || file.starts_with(".github/workflows/")
            && (file.ends_with(".yml") || file.ends_with(".yaml"))
}

/// Only repository prose and hosted workflows have a non-build contract.
/// Keep includes (including test-only and multiline ones) and build scripts
/// conservative. A test opening a directory at runtime still runs in the gate.
pub(super) fn changed(root: &Path, parent: &str, sha: &str) -> Result<Vec<String>, String> {
    let files = output(Command::new("git").current_dir(root).args([
        "diff",
        "--name-only",
        "--no-renames",
        "-z",
        parent,
        sha,
        "--",
    ]))?;
    let mut inputs = Vec::new();
    let mut names = Vec::new();
    for file in files.split_terminator('\0') {
        if !document(file) {
            inputs.push(file.to_owned());
            continue;
        }
        // The closing quote distinguishes a literal from e.g. a doc link.
        let name = file.rsplit('/').next().unwrap_or(file);
        names.push(format!("{name}\""));
    }
    if names.is_empty() {
        return Ok(inputs);
    }
    // A reference in a source that can embed a file is enough. Never infer
    // absence from a failed search. Dynamic readers must declare the directory
    // in the build script or keep their data outside these prose directories.
    let grep = |args: &[&str], paths: &[&str]| -> Result<Vec<String>, String> {
        let run = Command::new("git")
            .current_dir(root)
            .args(["grep", "-lz"])
            .args(args)
            .args([sha, "--"])
            .args(paths)
            .output()
            .map_err(|e| e.to_string())?;
        match run.status.code() {
            Some(0 | 1) => String::from_utf8(run.stdout)
                .map(|objects| objects.split_terminator('\0').map(str::to_owned).collect())
                .map_err(|e| e.to_string()),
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
    // A macro can assemble a path from pieces. The ordinary reader scan
    // need not know that path. Select the embedding source itself.
    let mut embeds: Vec<_> = scripts.into_iter().chain(directories).collect();
    let mut args = vec!["-F"];
    args.extend(names.iter().flat_map(|name| ["-e", name.as_str()]));
    for object in grep(&args, &["*.rs"])? {
        let source = output(
            Command::new("git")
                .current_dir(root)
                .args(["show", &object]),
        )?;
        // A plain function reading a file is runtime. If the source cannot
        // be tokenized, keep its package in the build.
        let embedded = match source.parse() {
            Ok(tokens) => macro_input(tokens, &names),
            Err(_) => true,
        };
        if embedded {
            embeds.push(object);
        }
    }
    for object in embeds {
        let (rev, path) = object.split_once(':').ok_or("missing source path")?;
        if rev != sha {
            return Err("unexpected source revision".into());
        }
        inputs.push(path.to_owned());
    }
    inputs.sort_unstable();
    inputs.dedup();
    Ok(inputs)
}

fn macro_input(tokens: proc_macro2::TokenStream, names: &[String]) -> bool {
    use proc_macro2::TokenTree;
    let mut may_embed = false;
    let mut invocation = false;
    for token in tokens {
        if let TokenTree::Group(group) = &token {
            if invocation {
                let arguments = group.stream().to_string();
                if names.iter().any(|name| arguments.contains(name)) {
                    return true;
                }
            } else if macro_input(group.stream(), names) {
                return true;
            }
        }
        // In `name ! (args)` the name decides whether the macro can embed
        // a file. Standard assertions and vectors evaluate expressions, so
        // check nested calls instead of treating expected values as paths.
        invocation = may_embed && matches!(&token, TokenTree::Punct(mark) if mark.as_char() == '!');
        may_embed = matches!(token, TokenTree::Ident(name) if !matches!(
            name.to_string().as_str(),
            "assert" | "assert_eq" | "assert_ne" | "debug_assert"
                | "debug_assert_eq" | "debug_assert_ne" | "vec"
        ));
    }
    false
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
        if !changed(root, parent, sha)?.is_empty() {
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
