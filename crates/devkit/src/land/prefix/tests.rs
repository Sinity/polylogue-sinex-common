use super::*;
use std::fs;

#[test]
fn the_slot_build_after_a_prefix_uses_its_own_dependency() {
    let lab = tempfile::tempdir().unwrap();
    let slot = lab.path().join("slot");
    let target = lab.path().join("target");
    fs::create_dir(&slot).unwrap();
    let git = |args: &[&str]| {
        output(
            Command::new("git")
                .current_dir(&slot)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@example.org",
                ])
                .args(args),
        )
        .unwrap()
        .trim()
        .to_owned()
    };
    git(&["init", "-q"]);
    fs::write(
        slot.join("Cargo.toml"),
        "[workspace]\nmembers=['a','b']\nresolver='2'",
    )
    .unwrap();
    for name in ["a", "b"] {
        fs::create_dir_all(slot.join(name).join("src")).unwrap();
        let dep = if name == "b" {
            "[dependencies]\na={path='../a'}"
        } else {
            ""
        };
        fs::write(
            slot.join(name).join("Cargo.toml"),
            format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n{dep}"),
        )
        .unwrap();
    }
    let a = slot.join("a/src/lib.rs");
    let b = slot.join("b/src/lib.rs");
    fs::write(&a, "pub const N:usize=1;").unwrap();
    fs::write(&b, "pub const VALUE:usize=a::N;").unwrap();
    let cargo = || {
        let mut command = crate::cargo_command();
        command
            .args(["check", "--offline"])
            .env("CARGO_INCREMENTAL", "1");
        command
    };
    let slot_build = || {
        output(
            cargo()
                .current_dir(&slot)
                .env("CARGO_TARGET_DIR", &target)
                .args(["-p", "a", "-p", "b", "--tests"]),
        )
        .unwrap()
    };
    slot_build();
    git(&["add", "."]);
    git(&["commit", "-qm", "Slot"]);
    let base = git(&["rev-parse", "HEAD"]);
    // Keep the slot's source timestamps unchanged while staging another tree.
    let branch = lab.path().join("branch");
    git(&[
        "worktree",
        "add",
        "--quiet",
        "--detach",
        branch.to_str().unwrap(),
    ]);
    fs::write(branch.join("a/src/lib.rs"), "pub const N:usize=2;").unwrap();
    git(&["-C", branch.to_str().unwrap(), "commit", "-qam", "Prefix"]);
    let prefix = git(&["-C", branch.to_str().unwrap(), "rev-parse", "HEAD"]);
    assert_eq!(
        check_in_clone(&slot, &base, &[prefix], &target, cargo).unwrap(),
        Verdict::default()
    );
    fs::write(&b, "const _: [();1] = [();a::N];").unwrap();
    slot_build();
}
