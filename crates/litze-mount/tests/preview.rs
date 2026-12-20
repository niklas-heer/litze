//! Preview CLI behavior: every version form and accurate help.

use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_litze-mount");

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn every_version_form_prints_the_package_version() -> TestResult {
    let expected = format!("litze-mount {}\n", env!("CARGO_PKG_VERSION"));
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
fn help_labels_mount_linux_only() -> TestResult {
    let out = Command::new(BIN).arg("--help").output()?;
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout)?;
    let mount = help
        .lines()
        .find(|line| line.contains("litze-mount mount "))
        .ok_or("no mount line")?;
    assert!(mount.ends_with("(Linux only)"), "{mount}");
    assert!(
        help.contains("On Linux, unmount with fusermount3"),
        "{help}"
    );
    assert!(help.contains("litze-mount version"), "{help}");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
#[test]
fn mount_elsewhere_names_the_platform() -> TestResult {
    let out = Command::new(BIN)
        .args(["mount", "state", "cache", "-", "dir"])
        .output()?;
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stderr)?.contains("only available on Linux"));
    Ok(())
}
