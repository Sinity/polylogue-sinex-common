use super::*;
use crate::process::Process;
use std::{
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

/// A service that answers with `answer`, or one that exits before that.
fn build(target: &Path, answer: Option<&str>) -> Vec<PathBuf> {
    let program = target.join("service");
    let body = answer.map_or("exit 3".to_owned(), |answer| {
        format!("echo {answer}; exec sleep 60")
    });
    // Cargo replaces its output in place.
    fs::write(&program, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    vec![program]
}

struct Service {
    process: Process,
    answer: String,
}

fn start(programs: &Path) -> Result<Service, String> {
    use std::io::{BufRead, BufReader};
    let (reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
    let mut command = Command::new(programs.join("service"));
    command.stdin(Stdio::null()).stdout(writer);
    let process = Process::start(&mut command)?;
    drop(command);
    let mut answer = String::new();
    BufReader::new(reader)
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    if answer.is_empty() {
        return Err("exited before it was ready".into());
    }
    Ok(Service {
        process,
        answer: answer.trim().to_owned(),
    })
}

fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[test]
fn a_build_that_does_not_start_leaves_the_previous_one_serving() {
    let checkout = tempfile::tempdir().unwrap();
    let target = checkout.path().join("target");
    fs::create_dir(&target).unwrap();
    let mut stack = Stack::start(checkout.path(), &build(&target, Some("first")), start).unwrap();
    let first = stack.running().unwrap().process.id();

    let broken = build(&target, None);
    assert_eq!(
        stack.replace(&broken, start).unwrap(),
        Replaced::Previous("exited before it was ready".into())
    );
    assert!(!alive(first));
    assert_eq!(stack.running().unwrap().answer, "first");

    let fixed = build(&target, Some("second"));
    assert_eq!(stack.replace(&fixed, start).unwrap(), Replaced::New);
    assert_eq!(stack.running().unwrap().answer, "second");
    // Only what is served is kept.
    let kept = target.join("devkit-serving");
    assert_eq!(fs::read_dir(&kept).unwrap().count(), 1);

    let last = stack.running().unwrap().process.id();
    drop(stack);
    assert!(!alive(last));
    assert!(!kept.exists());
}

#[test]
fn a_stack_that_is_down_comes_back_with_a_build_that_starts() {
    let checkout = tempfile::tempdir().unwrap();
    let target = checkout.path().join("target");
    fs::create_dir(&target).unwrap();
    let programs = build(&target, Some("up"));
    let mut stack = Stack::start(checkout.path(), &programs, start).unwrap();
    // As when a new build changed a store the previous one cannot read.
    let refused = |_: &Path| Err::<Service, _>("cannot read the store".to_owned());
    assert_eq!(
        stack.replace(&programs, refused).unwrap(),
        Replaced::Neither {
            new: "cannot read the store".into(),
            previous: "cannot read the store".into(),
        }
    );
    assert!(stack.running().is_none());
    assert_eq!(stack.replace(&programs, start).unwrap(), Replaced::New);
    assert_eq!(stack.running().unwrap().answer, "up");
}

#[test]
fn a_program_that_cannot_be_kept_leaves_the_stack_alone() {
    let checkout = tempfile::tempdir().unwrap();
    let target = checkout.path().join("target");
    fs::create_dir(&target).unwrap();
    let programs = build(&target, Some("up"));
    let mut stack = Stack::start(checkout.path(), &programs, start).unwrap();
    let pid = stack.running().unwrap().process.id();
    assert!(stack.replace(&[target.join("absent")], start).is_err());
    assert!(alive(pid));
    assert_eq!(stack.running().unwrap().process.id(), pid);
}
