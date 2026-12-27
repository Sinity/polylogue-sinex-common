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

    fn check(&self, base: &str, prefixes: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_xtask"))
            .args(["land", "--prefixes"])
            .arg(self.repo())
            .arg(self.dir.path().join("target"))
            .arg(base)
            .args(prefixes)
            .current_dir(self.repo())
            .env("XDG_STATE_HOME", self.dir.path().join("state"))
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .unwrap()
    }
}

#[track_caller]
fn assert_code(out: &Output, code: i32) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

const BROKEN: &str = "pub const N: usize = \"one\";\n";

#[test]
fn the_compiler_rejects_the_prefix_that_adds_the_error() {
    let (lab, base) = Lab::new("pub const N: usize = 1;\n");
    let good = lab.commit("a/src/lib.rs", "pub const N: usize = 2;\n");
    assert_code(&lab.check(&base, &[&good]), 0);
    let bad = lab.commit("a/src/lib.rs", BROKEN);
    // 40 plus the position of the rejected prefix.
    assert_code(&lab.check(&base, &[&good, &bad]), 41);
}

#[test]
fn a_prefix_on_a_broken_base_is_not_rejected_and_its_fix_passes() {
    let (lab, base) = Lab::new(BROKEN);
    let still = lab.commit(
        "a/src/lib.rs",
        &format!("{BROKEN}pub const M: usize = 1;\n"),
    );
    assert_code(&lab.check(&base, &[&still]), 39);
    let fixed = lab.commit("a/src/lib.rs", "pub const N: usize = 1;\n");
    assert_code(&lab.check(&still, &[&fixed]), 0);
}

#[test]
fn a_failure_the_compiler_did_not_report_is_an_interruption() {
    let (lab, base) = Lab::new("pub const N: usize = 1;\n");
    let stopped = lab.commit("a/build.rs", "fn main() { std::process::exit(1) }\n");
    let out = lab.check(&base, &[&stopped]);
    assert_code(&out, 1);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("was interrupted"), "{stderr}");
}
