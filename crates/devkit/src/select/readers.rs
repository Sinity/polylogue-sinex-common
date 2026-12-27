//! Which packages read a changed file that lies outside them.
//!
//! Their sources say so: a string literal with a `..` component, in an
//! `include_str!` relative to the source file or joined to the manifest
//! directory. Cargo's dependency files cannot answer this. They exist only
//! after the build this selection decides on, and omit what a test opens
//! while it runs. A path put together from pieces without a `..` literal
//! leading outside the package, or one naming only a directory above it, is
//! not recognised.
use super::*;

/// The rules by which files among `changed` select the tests of packages that
/// read them, by the file's path. A source that is not Rust the package can
/// compile reads nothing.
pub(super) fn of(
    root: &Path,
    packages: &[Package],
    changed: &[PathBuf],
) -> Result<BTreeMap<PathBuf, Vec<Rule>>, String> {
    let mut readers = BTreeMap::<PathBuf, Vec<Rule>>::new();
    for package in packages {
        let mut sources = Vec::new();
        rust_sources(&package.directory, &mut sources)?;
        for source in sources {
            let text = std::fs::read_to_string(&source)
                .map_err(|error| format!("{}: {error}", source.display()))?;
            // Ranges are everywhere; tokenizing is what costs.
            if !text.contains("../") {
                continue;
            }
            for (path, line) in outside_paths(root, package, &source, &text) {
                let mut read = changed.iter().filter(|file| file.starts_with(&path));
                let Some(first) = read.next() else {
                    continue;
                };
                let rule = rule(package, &source, &text, line);
                for file in std::iter::once(first).chain(read) {
                    let rules = readers.entry(file.clone()).or_default();
                    if !rules.contains(&rule) {
                        rules.push(rule.clone());
                    }
                }
            }
        }
    }
    Ok(readers)
}

fn rust_sources(directory: &Path, sources: &mut Vec<PathBuf>) -> Result<(), String> {
    let error = |error: std::io::Error| format!("{}: {error}", directory.display());
    for entry in std::fs::read_dir(directory).map_err(error)? {
        let entry = entry.map_err(error)?;
        let kind = entry.file_type().map_err(error)?;
        let path = entry.path();
        if kind.is_dir() {
            if entry.file_name() != "target" && entry.file_name() != ".git" {
                rust_sources(&path, sources)?;
            }
        } else if kind.is_file() && path.extension().is_some_and(|extension| extension == "rs") {
            sources.push(path);
        }
    }
    Ok(())
}

/// The workspace paths outside the package that the source's literals name,
/// with each literal's line.
fn outside_paths(
    root: &Path,
    package: &Package,
    source: &Path,
    text: &str,
) -> Vec<(PathBuf, usize)> {
    let Ok(tokens) = text.parse::<proc_macro2::TokenStream>() else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    functions::each_token(tokens, &mut |token| {
        let proc_macro2::TokenTree::Literal(literal) = token else {
            return;
        };
        let syn::Lit::Str(value) = syn::Lit::new(literal.clone()) else {
            return;
        };
        let value = value.value();
        // `concat!(env!("CARGO_MANIFEST_DIR"), "/../docs")`
        let named = Path::new(value.trim_start_matches('/'));
        if !named
            .components()
            .any(|component| component == Component::ParentDir)
        {
            return;
        }
        for base in [source.parent(), Some(package.directory.as_path())]
            .into_iter()
            .flatten()
        {
            let path = lexical(&base.join(named));
            if path.starts_with(root)
                && !path.starts_with(&package.directory)
                && !package.directory.starts_with(&path)
            {
                paths.push((path, literal.span().start().line));
            }
        }
    });
    paths
}

/// The narrowest tests that cover a read at `line` of `source`: the test
/// holding it, every test of the file when only this file can use the item
/// holding it, else the package's own tests or also its dependents'.
fn rule(package: &Package, source: &Path, text: &str, line: usize) -> Rule {
    let name = package.name.clone();
    let tests = functions::test_functions(text).unwrap_or_default();
    if let Some(test) = tests
        .iter()
        .find(|test| test.start <= line && line <= test.end)
    {
        return Rule::ReadByTests(name, [test.name.clone()].into());
    }
    if !test_only(package, source) {
        return Rule::ReadBySource(name);
    }
    if !tests.is_empty() && private_to_file(text, line) {
        return Rule::ReadByTests(name, tests.into_iter().map(|test| test.name).collect());
    }
    Rule::ReadByTestSource(name)
}

/// Whether the top-level item at `line` is visible in its own file alone: it
/// is private and the file has no child module in another file.
fn private_to_file(text: &str, line: usize) -> bool {
    use syn::spanned::Spanned;
    let Ok(file) = syn::parse_file(text) else {
        return false;
    };
    let holds = |item: &syn::Item| {
        let span = item.span();
        span.start().line <= line && line <= span.end().line
    };
    let mut held = file.items.iter().filter(|item| holds(item));
    let visibility = match (held.next(), held.next()) {
        (Some(syn::Item::Fn(item)), None) => &item.vis,
        (Some(syn::Item::Const(item)), None) => &item.vis,
        (Some(syn::Item::Static(item)), None) => &item.vis,
        _ => return false,
    };
    matches!(visibility, syn::Visibility::Inherited)
        && !file
            .items
            .iter()
            .any(|item| matches!(item, syn::Item::Mod(module) if module.content.is_none()))
}

#[cfg(test)]
mod tests;
