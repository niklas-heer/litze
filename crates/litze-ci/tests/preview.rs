//! Preview CLI behavior: every version form and accurate help.

use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_litze-ci");

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn every_version_form_prints_the_package_version() -> TestResult {
    let expected = format!("litze-ci {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V", "version"] {
        let out = Command::new(BIN).arg(flag).output()?;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout)?, expected);
        assert_eq!(out.stderr, [0_u8; 0]);
    }
    let extra = Command::new(BIN).args(["version", "extra"]).output()?;
    assert!(!extra.status.success());
    assert_eq!(extra.stdout, [0_u8; 0]);
    Ok(())
}

#[test]
fn help_lists_version() -> TestResult {
    let out = Command::new(BIN).arg("--help").output()?;
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout)?.contains("litze-ci version"));
    Ok(())
}
