//! The landing queue's prefix check through this repository's own `compile`
//! command and the real compiler.
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.org",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

struct Lab {
    dir: tempfile::TempDir,
}

impl Lab {
    /// A committed workspace of one package with `lib` as its source.
    fn new(lib: &str) -> (Self, String) {
        let lab = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(lab.repo().join("a/src")).unwrap();
        git(&lab.repo(), &["init", "-q"]);
        for (path, text) in [
            ("Cargo.toml", "[workspace]\nmembers=['a']\nresolver='2'\n"),
            (
                "a/Cargo.toml",
                "[package]\nname='a'\nversion='0.1.0'\nedition='2021'\n",
            ),
            (
                "Cargo.lock",
                "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\n",
            ),
        ] {
            fs::write(lab.repo().join(path), text).unwrap();
        }
        let base = lab.commit("a/src/lib.rs", lib);
        (lab, base)
    }

    fn repo(&self) -> std::path::PathBuf {
        self.dir.path().join("repo")
    }

    fn commit(&self, path: &str, text: &str) -> String {
        fs::write(self.repo().join(path), text).unwrap();
        git(&self.repo(), &["add", "."]);
        git(&self.repo(), &["commit", "-qm", "Change"]);
        git(&self.repo(), &["rev-parse", "HEAD"])
    }

    fn check(&self, base: &str, prefixes: &[&str]) -> (Output, Option<String>) {
        let verdict = self.dir.path().join("verdict");
        let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
            .args(["land", "--prefixes"])
            .arg(self.repo())
            .arg(self.dir.path().join("target"))
            .arg(&verdict)
            .arg(base)
            .args(prefixes)
            .current_dir(self.repo())
            .env("XDG_STATE_HOME", self.dir.path().join("state"))
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .unwrap();
        (output, fs::read_to_string(verdict).ok())
    }

    /// The positions the job left unchecked, and the one it rejected with
    /// whether the compiler said why.
    #[track_caller]
    fn verdict(&self, base: &str, prefixes: &[&str]) -> (Vec<u64>, Option<(u64, bool)>) {
        let (output, verdict) = self.check(base, prefixes);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let verdict: serde_json::Value = serde_json::from_str(&verdict.expect(&stderr)).unwrap();
        let unchecked = verdict["unchecked"].as_array().unwrap();
        let rejected = &verdict["rejected"];
        (
            unchecked.iter().map(|i| i.as_u64().unwrap()).collect(),
            (!rejected.is_null()).then(|| {
                (
                    rejected["index"].as_u64().unwrap(),
                    rejected["compiler"].as_bool().unwrap(),
                )
            }),
        )
    }
}

const GOOD: &str = "pub const N: usize = 1;\n";
const BROKEN: &str = "pub const N: usize = \"one\";\n";

#[test]
fn the_compiler_rejects_the_prefix_that_adds_the_error() {
    let (lab, base) = Lab::new(GOOD);
    let good = lab.commit("a/src/lib.rs", "pub const N: usize = 2;\n");
    assert_eq!(lab.verdict(&base, &[&good]), (vec![], None));
    let bad = lab.commit("a/src/lib.rs", BROKEN);
    assert_eq!(
        lab.verdict(&base, &[&good, &bad]),
        (vec![], Some((1, true)))
    );
}

#[test]
fn prefixes_after_one_on_a_broken_base_are_still_checked() {
    let (lab, base) = Lab::new(BROKEN);
    let still = lab.commit(
        "a/src/lib.rs",
        &format!("{BROKEN}pub const M: usize = 1;\n"),
    );
    let fixed = lab.commit("a/src/lib.rs", GOOD);
    assert_eq!(lab.verdict(&base, &[&still, &fixed]), (vec![0], None));
    let bad = lab.commit("a/src/lib.rs", "pub const N: usize = 'c';\n");
    assert_eq!(
        lab.verdict(&base, &[&still, &fixed, &bad]),
        (vec![0], Some((2, true)))
    );
}

#[test]
fn a_failing_build_script_is_rejected_unless_the_tree_before_fails_too() {
    let (lab, base) = Lab::new(GOOD);
    let script = lab.commit("a/build.rs", "fn main() { std::process::exit(1) }\n");
    assert_eq!(lab.verdict(&base, &[&script]), (vec![], Some((0, false))));
    let next = lab.commit("a/src/lib.rs", "pub const N: usize = 2;\n");
    assert_eq!(lab.verdict(&script, &[&next]), (vec![0], None));
}

#[test]
fn a_full_disk_is_no_verdict() {
    // As the linker, through the compiler, and as a build script say it.
    for (path, text) in [
        (
            "a/src/lib.rs",
            "compile_error!(\"No space left on device\");\n",
        ),
        (
            "a/build.rs",
            "fn main() { panic!(\"No space left on device\") }\n",
        ),
    ] {
        let (lab, base) = Lab::new(GOOD);
        let full = lab.commit(path, text);
        let (output, verdict) = lab.check(&base, &[&full]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert_eq!(verdict, None);
        assert!(stderr.contains("a disk or tmpfs is full"), "{stderr}");
    }
}
