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

#[test]
fn runtime_docs_skip_cargo_and_keep_the_position_of_the_next_error() {
    // Even on a broken base a test that opens this file cannot make the
    // compiler see a change. Checking it would produce an unchecked verdict.
    let (lab, base) = Lab::new(&format!(
        "{BROKEN}#[test] fn reads() {{let text = std::fs::read_to_string(\"../docs/guide.md\"); assert!(text.is_ok());}}\n"
    ));
    fs::create_dir(lab.repo().join("docs")).unwrap();
    let docs = lab.commit("docs/guide.md", "updated");
    let fixed = lab.commit("a/src/lib.rs", GOOD);
    let next = lab.commit("docs/next.md", "more");
    let bad = lab.commit("a/src/lib.rs", BROKEN);
    assert_eq!(
        lab.verdict(&base, &[&docs, &fixed, &next, &bad]),
        (vec![], Some((3, true)))
    );
}

#[test]
fn embedded_docs_are_build_inputs_even_in_tests() {
    let (lab, _) = Lab::new(
        "#[cfg(test)] const _: &[u8; 1] = include_bytes!(\n  \"../../docs/guide.md\"\n);\n",
    );
    fs::create_dir(lab.repo().join("docs")).unwrap();
    let base = lab.commit("docs/guide.md", "a");
    let wrong = lab.commit("docs/guide.md", "ab");
    assert_eq!(lab.verdict(&base, &[&wrong]), (vec![], Some((0, true))));
}

#[test]
fn a_known_empty_selection_never_falls_back_to_the_workspace() {
    let (lab, base) = Lab::new(BROKEN);
    fs::create_dir(lab.repo().join("notes")).unwrap();
    let prose = lab.commit("notes/howto.md", "guidelines");
    assert_eq!(lab.verdict(&base, &[&prose]), (vec![], None));
}

#[test]
fn the_parent_of_a_new_package_has_no_targets_for_it() {
    // Checking all packages on the parent would find the unrelated error in
    // "a" and let "another" through without a verdict.
    let (lab, _) = Lab::new(BROKEN);
    let base = lab.commit("Cargo.toml", "[workspace]\nmembers=['a*']\nresolver='2'\n");
    fs::create_dir_all(lab.repo().join("another/src")).unwrap();
    fs::write(
        lab.repo().join("another/Cargo.toml"),
        "[package]\nname='another'\nversion='0.1.0'\nedition='2021'\n",
    )
    .unwrap();
    let added = lab.commit("another/src/lib.rs", BROKEN);
    assert_eq!(lab.verdict(&base, &[&added]), (vec![], Some((0, false))));
}

fn two_packages(first: &str) -> (Lab, String) {
    let (lab, _) = Lab::new(first);
    fs::create_dir_all(lab.repo().join("b/src")).unwrap();
    fs::write(
        lab.repo().join("b/Cargo.toml"),
        "[package]\nname='b'\nversion='0.1.0'\nedition='2021'\n",
    )
    .unwrap();
    fs::write(lab.repo().join("b/src/lib.rs"), GOOD).unwrap();
    fs::write(lab.repo().join("Cargo.lock"), "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"b\"\nversion = \"0.1.0\"\n").unwrap();
    let base = lab.commit(
        "Cargo.toml",
        "[workspace]\nmembers=['a','b']\nresolver='2'\n",
    );
    (lab, base)
}

#[test]
fn runtime_readers_cannot_mask_an_error_in_the_code_landing_with_a_guide() {
    let (lab, base) = two_packages(&format!(
        r#"{BROKEN}#[test] fn reads() {{ std::fs::read_dir("../docs").unwrap(); }}"#
    ));
    fs::create_dir(lab.repo().join("docs")).unwrap();
    fs::write(lab.repo().join("docs/guide.md"), "guide").unwrap();
    let bad = lab.commit("b/src/lib.rs", BROKEN);
    assert_eq!(lab.verdict(&base, &[&bad]), (vec![], Some((0, true))));
}

#[test]
fn a_mixed_change_still_checks_the_package_embedding_the_guide() {
    // No single literal identifies the document. Discover the embedding
    // package even though the tooling change already selects a package.
    let (lab, _) = two_packages(
        r#"#[macro_use] mod macros;
const _: &[u8; 1] = page!("guide.md");"#,
    );
    fs::write(lab.repo().join("a/src/macros.rs"),
        r#"macro_rules! page { ($file:literal) => { include_bytes!(concat!("../../", "docs/", $file)) } }"#).unwrap();
    fs::create_dir(lab.repo().join("docs")).unwrap();
    let base = lab.commit("docs/guide.md", "a");
    fs::write(lab.repo().join("docs/guide.md"), "ab").unwrap();
    let bad = lab.commit("b/src/lib.rs", "pub const M: usize = 2;\n");
    assert_eq!(lab.verdict(&base, &[&bad]), (vec![], Some((0, true))));
}

#[test]
fn only_the_new_packages_of_each_step_need_checking() {
    let (lab, base) = two_packages(BROKEN);
    let still_broken = lab.commit("a/src/lib.rs", &format!("{BROKEN}\n"));
    let independent = lab.commit("b/src/lib.rs", "pub const M: usize = 2;\n");
    let bad = lab.commit("b/src/lib.rs", BROKEN);
    assert_eq!(
        lab.verdict(&base, &[&still_broken, &independent, &bad]),
        (vec![0, 1], Some((2, true)))
    );
}

#[test]
fn an_ignored_error_stops_the_merge_before_compiling() {
    let (lab, _) = Lab::new("pub fn valid() {}\n");
    fs::create_dir(lab.repo().join("dev")).unwrap();
    let base = lab.commit("dev/verbs.json", include_str!("../../dev/verbs.json"));
    lab.commit(
        "a/src/lib.rs",
        "pub fn bad() {\n    let _lost = std::fs::read(\"file\");\n}\n",
    );
    let target = lab.dir.path().join("target");
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("check")
        .current_dir(lab.repo())
        .env("XDG_STATE_HOME", lab.dir.path().join("state"))
        .env("CARGO_TARGET_DIR", &target)
        .env("DEVKIT_TEST_BASE", base)
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("_lost"),
        "{output:?}"
    );
    assert!(!target.join("debug").exists());
}

#[test]
fn a_workflow_only_gate_runs_without_building_any_package() {
    let (lab, _) = Lab::new(BROKEN);
    fs::create_dir(lab.repo().join("dev")).unwrap();
    let base = lab.commit("dev/verbs.json", include_str!("../../dev/verbs.json"));
    fs::create_dir_all(lab.repo().join(".github/workflows")).unwrap();
    lab.commit(".github/workflows/check.yml", "name: Scheduled checks\n");
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("check")
        .current_dir(lab.repo())
        .env("XDG_STATE_HOME", lab.dir.path().join("state"))
        .env("CARGO_TARGET_DIR", lab.dir.path().join("target"))
        .env("DEVKIT_TEST_BASE", base)
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(!lab.dir.path().join("target/debug").exists());
}

#[test]
fn a_macro_in_another_module_can_embed_a_document() {
    let (lab, _) =
        Lab::new("#[macro_use] mod macros;\nconst _: &[u8; 1] = page!(\"../../docs/guide.md\");\n");
    fs::write(
        lab.repo().join("a/src/macros.rs"),
        "macro_rules! page { ($path:literal) => { include_bytes!($path) } }\n",
    )
    .unwrap();
    fs::create_dir(lab.repo().join("docs")).unwrap();
    let base = lab.commit("docs/guide.md", "a");
    let wrong = lab.commit("docs/guide.md", "ab");
    assert_eq!(lab.verdict(&base, &[&wrong]), (vec![], Some((0, true))));
}

#[test]
fn a_filename_in_a_fixture_is_not_an_embedded_readme() {
    let (lab, base) = Lab::new(&format!(
        r#"{BROKEN}
        #[test] fn names() {{
            let actual = vec!["README.md".to_owned()];
            assert_eq!(actual, ["README.md"]);
        }}"#
    ));
    let readme = lab.commit("README.md", "notes");
    assert_eq!(lab.verdict(&base, &[&readme]), (vec![], None));
}

#[test]
fn an_include_inside_an_assertion_still_depends_on_the_file() {
    let (lab, _) = Lab::new(
        r#"#[test] fn read() {
            assert_eq!(include_bytes!("../../README.md") as &[u8; 1], b"a");
        }"#,
    );
    let base = lab.commit("README.md", "a");
    let wrong = lab.commit("README.md", "ab");
    assert_eq!(lab.verdict(&base, &[&wrong]), (vec![], Some((0, true))));
}
