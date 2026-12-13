//! A check that tracked files do not use words a repository has replaced.
//!
//! The repository keeps a list, one entry per line: `word -> replacement`.
//! Blank lines and lines starting with `#` are ignored. A word may be a
//! phrase. Matching ignores case and needs a non-word character (or the
//! line's edge) on both sides, so `cat` does not match `catalog` or
//! `cat_name`. A line containing `plain-words: allow` is skipped, for names
//! fixed by an outside format. The list file itself is never checked.
use std::path::Path;
use std::process::Command;

/// One banned word and what to write instead.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub word: String,
    pub replacement: String,
}

/// One use of a banned word.
#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub path: String,
    pub line: usize,
    pub word: String,
    pub replacement: String,
}

const ALLOW: &str = "plain-words: allow";

/// Parse the list. A line without `->` is an error naming its number.
pub fn parse(list: &str) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    for (index, line) in list.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (word, replacement) = line
            .split_once("->")
            .ok_or_else(|| format!("line {}: expected `word -> replacement`", index + 1))?;
        let word = word.trim().to_lowercase();
        if word.is_empty() {
            return Err(format!("line {}: empty word", index + 1));
        }
        entries.push(Entry {
            word,
            replacement: replacement.trim().into(),
        });
    }
    Ok(entries)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Uses of `entries` in one file's text.
pub fn scan(path: &str, text: &str, entries: &[Entry]) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.contains(ALLOW) {
            continue;
        }
        let lower = line.to_lowercase();
        for entry in entries {
            let found = lower.match_indices(&entry.word).any(|(start, _)| {
                let end = start + entry.word.len();
                !lower[..start].chars().next_back().is_some_and(is_word_char)
                    && !lower[end..].chars().next().is_some_and(is_word_char)
            });
            if found {
                findings.push(Finding {
                    path: path.into(),
                    line: index + 1,
                    word: entry.word.clone(),
                    replacement: entry.replacement.clone(),
                });
            }
        }
    }
    findings
}

/// Check every file Git tracks under `root` against the list at `list`
/// (relative to `root`). Files that are not UTF-8 text are skipped.
pub fn check(root: &Path, list: &str) -> crate::Result {
    let entries =
        parse(&std::fs::read_to_string(root.join(list)).map_err(|e| format!("{list}: {e}"))?)
            .map_err(|e| format!("{list}: {e}"))?;
    let output = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .map_err(|e| format!("git ls-files: {e}"))?;
    if !output.status.success() {
        return Err(format!("git ls-files: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    let mut findings = Vec::new();
    for path in String::from_utf8_lossy(&output.stdout).split('\0') {
        if path.is_empty() || path == list {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(root.join(path)) {
            findings.extend(scan(path, &text, &entries));
        }
    }
    if findings.is_empty() {
        return Ok(());
    }
    let report: Vec<String> = findings
        .iter()
        .map(|f| {
            format!(
                "{}:{}: `{}`: write {}",
                f.path, f.line, f.word, f.replacement
            )
        })
        .collect();
    Err(format!(
        "replaced words in use (see {list}; mark an unavoidable line with `{ALLOW}`):\n{}",
        report.join("\n")
    )
    .into())
}

#[cfg(test)]
mod tests;
