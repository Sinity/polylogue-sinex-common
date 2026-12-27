use super::{ask, number, properties};
use std::{collections::BTreeMap, process::Command};

/// A stand-in for systemctl that runs `script` with the arguments it is given.
fn manager(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script, "systemctl"]);
    command
}

#[test]
fn an_answer_loses_only_the_whitespace_around_it() {
    let answer = ask(
        manager(r#"printf 'args=%s\nSlice=a b.slice \n\n' "$*""#),
        &["show", "x.service"],
    )
    .unwrap();
    assert_eq!(answer, "args=--user show x.service\nSlice=a b.slice");
    assert_eq!(
        properties(&answer),
        BTreeMap::from([
            ("args".to_owned(), "--user show x.service".to_owned()),
            ("Slice".to_owned(), "a b.slice".to_owned()),
        ])
    );
}

#[test]
fn a_failure_gives_the_managers_reason_and_the_question() {
    assert_eq!(
        ask(
            manager("echo partial; echo ' Failed to connect to bus ' >&2; exit 1"),
            &["whoami"],
        ),
        Err("systemctl --user whoami: Failed to connect to bus".to_owned())
    );
    let silent = ask(manager("exit 3"), &["is-active", "x"]).unwrap_err();
    assert!(silent.contains("exit status: 3"), "{silent}");
}

#[test]
fn a_host_without_systemd_has_no_manager() {
    let missing = ask(Command::new("/nonexistent/systemctl"), &["whoami"]).unwrap_err();
    assert!(missing.starts_with("systemctl: "), "{missing}");
}

#[test]
fn an_unknown_number_is_none() {
    assert_eq!(number("4096"), Some(4096));
    assert_eq!(number("0"), Some(0));
    for unknown in ["[not set]", "18446744073709551615", ""] {
        assert_eq!(number(unknown), None, "{unknown}");
    }
}
