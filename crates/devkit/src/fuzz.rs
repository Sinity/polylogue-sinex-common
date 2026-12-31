//! Discover and execute cargo-fuzz targets, keeping corpora and crash files.
use crate::{Run, cargo_command};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, clap::Subcommand)]
pub enum Fuzz {
    List,
    Run {
        target: String,
        #[arg(long)]
        seconds: u64,
        #[arg(long)]
        memory_mb: u64,
        #[arg(long)]
        output: PathBuf,
    },
    Replay {
        target: String,
        input: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
}

fn targets(root: &Path) -> Result<BTreeMap<String, Vec<String>>, String> {
    let manifest = root.join("fuzz/Cargo.toml");
    let metadata = crate::cargo_metadata(
        root,
        &[
            std::ffi::OsStr::new("--no-deps"),
            std::ffi::OsStr::new("--manifest-path"),
            manifest.as_os_str(),
        ],
    )?;
    let packages = metadata["packages"]
        .as_array()
        .ok_or("fuzz packages missing")?;
    let mut names = BTreeMap::new();
    for package in packages {
        if package["metadata"]["cargo-fuzz"] != true {
            continue;
        }
        for target in package["targets"]
            .as_array()
            .ok_or("fuzz targets missing")?
        {
            if target["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"))
            {
                let name = target["name"].as_str().ok_or("fuzz target name missing")?;
                let features = target
                    .get("required-features")
                    .map(|value| serde_json::from_value(value.clone()))
                    .transpose()
                    .map_err(|e| format!("{name} required-features: {e}"))?
                    .unwrap_or_default();
                names.insert(name.to_owned(), features);
            }
        }
    }
    if names.is_empty() {
        return Err("no fuzz targets declared".into());
    }
    Ok(names)
}

pub fn execute(run: &mut Run, options: &Fuzz, env: &[(String, String)]) -> Result<(), String> {
    let result = targets(&run.root).and_then(|names| {
        execute_with(run, options, names, || {
            let mut command = cargo_command();
            command.envs(env.iter().cloned());
            command
        })
    });
    run.fail_with(&result);
    result
}

fn execute_with(
    run: &mut Run,
    options: &Fuzz,
    names: BTreeMap<String, Vec<String>>,
    cargo: impl Fn() -> std::process::Command,
) -> Result<(), String> {
    let (target, output, budget, input) = match options {
        Fuzz::List => {
            for name in names.keys() {
                println!("{name}");
            }
            return Ok(());
        }
        Fuzz::Run {
            target,
            seconds,
            memory_mb,
            output,
        } => {
            if *seconds == 0 || *memory_mb == 0 {
                return Err("fuzz duration and memory budget must be positive".into());
            }
            (target, output, Some((*seconds, *memory_mb)), None)
        }
        Fuzz::Replay {
            target,
            input,
            output,
        } => (
            target,
            output,
            None,
            Some(fs::canonicalize(input).map_err(|e| format!("replay input: {e}"))?),
        ),
    };
    if input.as_ref().is_some_and(|path| !path.is_file()) {
        return Err("replay input must be a file".into());
    }
    let Some(features) = names.get(target) else {
        return Err(format!(
            "unknown fuzz target {target}; available: {}",
            names.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    };
    fs::create_dir_all(output).map_err(|e| e.to_string())?;
    let output = fs::canonicalize(output).map_err(|e| e.to_string())?;
    let corpus = output.join("corpus");
    let artifacts = output.join("artifacts");
    fs::create_dir_all(&corpus).map_err(|e| e.to_string())?;
    fs::create_dir_all(&artifacts).map_err(|e| e.to_string())?;
    if budget.is_some() {
        seed_corpus(&run.root.join("fuzz/seeds").join(target), &corpus)?;
    }
    let mut command = cargo();
    if let Some(extra) = std::env::var_os("DEVKIT_FUZZ_RUSTFLAGS") {
        let mut flags = std::env::var_os("RUSTFLAGS").unwrap_or_default();
        if !flags.is_empty() {
            flags.push(" ");
        }
        flags.push(extra);
        command.env("RUSTFLAGS", flags);
    }
    // cargo-fuzz needs unstable sanitizer flags on the pinned stable Nix compiler.
    // Projects with external sanitizer runtimes supply their linker flags above.
    command
        .env("RUSTC_BOOTSTRAP", "1")
        .args(["fuzz", "run", target]);
    // A target that declares its own dependencies does not need the
    // other binaries' instrumented code. Replay uses the same selection.
    if !features.is_empty() {
        command.args(["--no-default-features", "--features", &features.join(",")]);
    }
    if let Some(input) = input {
        command.arg(input);
    } else {
        command.arg(corpus);
    }
    command
        .arg("--")
        .arg(format!("-artifact_prefix={}/", artifacts.display()));
    if let Some((seconds, memory)) = budget {
        command
            .arg(format!("-max_total_time={seconds}"))
            .arg(format!("-rss_limit_mb={memory}"));
    } else {
        command.arg("-runs=1");
    }
    let cxx = std::process::Command::new("g++")
        .arg("-print-file-name=libstdc++.so.6")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| {
            let path = PathBuf::from(s.trim());
            if path.is_absolute() {
                path.parent().map(Path::to_path_buf)
            } else {
                None
            }
        });
    let libraries = library_paths(
        std::env::var_os("LD_LIBRARY_PATH").as_deref(),
        std::env::var("NIX_LDFLAGS").ok().as_deref(),
        cxx.as_deref(),
    );
    command.env(
        "LD_LIBRARY_PATH",
        std::env::join_paths(libraries).map_err(|e| e.to_string())?,
    );
    println!("fuzz artifacts: {}", output.display());
    run.command("fuzz", &mut command)?;
    Ok(())
}
#[cfg(test)]
mod tests;

fn library_paths(
    existing: Option<&std::ffi::OsStr>,
    flags: Option<&str>,
    cxx: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(flags) = flags {
        let mut words = flags.split_whitespace();
        while let Some(word) = words.next() {
            let path = if word == "-L" {
                words.next()
            } else {
                word.strip_prefix("-L")
            };
            if let Some(path) = path.filter(|s| !s.is_empty()) {
                paths.push(PathBuf::from(path));
            }
        }
    }
    if let Some(cxx) = cxx {
        paths.push(cxx.to_path_buf());
    }
    if let Some(existing) = existing {
        paths.extend(std::env::split_paths(existing).filter(|p| !p.as_os_str().is_empty()));
    }
    let mut unique = Vec::new();
    for path in paths {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    unique
}

fn seed_corpus(seeds: &Path, corpus: &Path) -> Result<(), String> {
    let entries = match fs::read_dir(seeds) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("seed directory {}: {e}", seeds.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
            return Err(format!(
                "fuzz seed must be a file: {}",
                entry.path().display()
            ));
        }
        let bytes = fs::read(entry.path()).map_err(|e| e.to_string())?;
        let path = corpus.join(format!("seed-{}", blake3::hash(&bytes)));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                file.write_all(&bytes).map_err(|e| e.to_string())?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if fs::read(&path).map_err(|e| e.to_string())? != bytes {
                    return Err(format!("fuzz seed differs at {}", path.display()));
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}
