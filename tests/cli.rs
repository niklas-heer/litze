//! End-to-end tests of the `litze` binary.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::process::{Command, Output};

fn litze(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_litze"))
        .args(args)
        .output()
        .expect("run litze")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn demo_passes_each_agent_and_rejects_the_combination() {
    let output = litze(&["demo"]);
    assert!(output.status.success());
    let text = stdout(&output);

    let expected_in_order = [
        "2 attempts x 2s = 4s (limit 6s)  pass",
        "agent-a: config/retry.toml attempts 2 -> 3",
        "3 attempts x 2s = 6s (limit 6s)  pass",
        "agent-b: config/http.toml timeout_secs 2 -> 3",
        "2 attempts x 3s = 6s (limit 6s)  pass",
        "compose agent-a + agent-b",
        "no conflicts; candidate changes config/http.toml, config/retry.toml",
        "3 attempts x 3s = 9s (limit 6s)  FAIL",
        "candidate rejected",
        "delete/edit conflict on config/http.toml between agent-b, agent-c",
        "candidate not built",
        "base unchanged",
    ];
    let mut rest = text.as_str();
    for needle in expected_in_order {
        let at = rest
            .find(needle)
            .unwrap_or_else(|| panic!("missing {needle:?} in order:\n{text}"));
        rest = &rest[at + needle.len()..];
    }
}

#[test]
fn demo_output_is_deterministic() {
    assert_eq!(stdout(&litze(&["demo"])), stdout(&litze(&["demo"])));
}

#[test]
fn help_and_version() {
    let help = litze(&["--help"]);
    assert!(help.status.success());
    assert!(stdout(&help).contains("demo"));

    let version = litze(&["--version"]);
    assert_eq!(
        stdout(&version).trim(),
        format!("litze {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn unknown_command_fails_with_usage() {
    let output = litze(&["merge"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("unknown arguments: merge"));
    assert!(stderr.contains("Usage: litze"));
    assert_eq!(output.stdout, b"");
}
