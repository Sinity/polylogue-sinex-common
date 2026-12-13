//! A check that tracked files do not use words a repository has replaced.
//!
//! The repository keeps a list, one entry per line: `word -> replacement`.
//! Blank lines and lines starting with `#` are ignored. A word may be a
//! phrase. Each line and each word is split into lowercase words at every
//! character that is not a letter or digit (so `_` and `-` separate words),
//! at a lowercase-to-uppercase change, before the last capital of a capital
//! run followed by lowercase, and between letters and digits. A word matches
//! a whole run of those words, so `cat` matches `cat_name` and `CatName` but
//! not `catalog`, and `old thing` matches `old_thing` and `OldThing`. A line
//! containing `plain-words: allow` is skipped, for names fixed by an outside
//! format. The list file itself is never checked.
//!
//! A line `exclude: <path>` skips one tracked file, given relative to the
//! checked root, for a generated file that cannot carry the marker. Each
//! excluded path must be tracked, so an exclusion does not outlive its file.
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

/// A parsed list: the banned words and the files not checked.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct List {
    pub entries: Vec<Entry>,
    pub excluded: Vec<String>,
}

const ALLOW: &str = "plain-words: allow";
const EXCLUDE: &str = "exclude:";

/// Parse the list. A line that is neither `exclude: <path>` nor contains
/// `->` is an error naming its number.
pub fn parse(list: &str) -> Result<List, String> {
    let mut entries = Vec::new();
    let mut excluded = Vec::new();
    for (index, line) in list.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(path) = line.strip_prefix(EXCLUDE) {
            let path = path.trim();
            if path.is_empty() {
                return Err(format!("line {}: empty excluded path", index + 1));
            }
            excluded.push(path.into());
            continue;
        }
        let (word, replacement) = line
            .split_once("->")
            .ok_or_else(|| format!("line {}: expected `word -> replacement`", index + 1))?;
        let word = words(word).join(" ");
        if word.is_empty() {
            return Err(format!("line {}: empty word", index + 1));
        }
        entries.push(Entry {
            word,
            replacement: replacement.trim().into(),
        });
    }
    Ok(List { entries, excluded })
}

/// The lowercase words of `text`, split as the module documentation says.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    for run in text.split(|c: char| !c.is_alphanumeric()) {
        let chars: Vec<char> = run.chars().collect();
        let mut word = String::new();
        for (i, &c) in chars.iter().enumerate() {
            if let Some(&prev) = i.checked_sub(1).map(|p| &chars[p]) {
                let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
                let split = (prev.is_lowercase() && c.is_uppercase())
                    || (prev.is_uppercase() && c.is_uppercase() && next_lower)
                    || (prev.is_numeric() != c.is_numeric());
                if split {
                    words.push(std::mem::take(&mut word));
                }
            }
            word.extend(c.to_lowercase());
        }
        if !word.is_empty() {
            words.push(word);
        }
    }
    words
}

/// Uses of `entries` in one file's text.
pub fn scan(path: &str, text: &str, entries: &[Entry]) -> Vec<Finding> {
    let entries: Vec<(&Entry, Vec<&str>)> = entries
        .iter()
        .map(|entry| (entry, entry.word.split(' ').collect()))
        .collect();
    let mut findings = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.contains(ALLOW) {
            continue;
        }
        let line_words = words(line);
        for (entry, wanted) in &entries {
            if line_words
                .windows(wanted.len())
                .any(|w| w == wanted.as_slice())
            {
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
    let List { entries, excluded } =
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
    let tracked = String::from_utf8_lossy(&output.stdout);
    let tracked: Vec<&str> = tracked.split('\0').filter(|p| !p.is_empty()).collect();
    if let Some(stale) = excluded.iter().find(|p| !tracked.contains(&p.as_str())) {
        return Err(format!("{list}: excluded path {stale} is not a tracked file").into());
    }
    let mut findings = Vec::new();
    for path in tracked {
        if path == list || excluded.iter().any(|p| p == path) {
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
