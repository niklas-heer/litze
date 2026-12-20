//! Preview CLI behavior: versions and the machine-readable status.

use std::{fmt::Write as _, fs, path::PathBuf, process::Command};

use litze::{Check, ComposeError, compose, compose_with};
use litze_store::{Disk, Store};
use serde_json::{Value, json};

const SYNC: &str = env!("CARGO_BIN_EXE_litze-sync");

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn fresh(name: &str) -> std::io::Result<PathBuf> {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("sync-preview-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path)?;
    Ok(path)
}

/// Store a base, two conflicting drafts, the decision between them and a
/// passing release of the result.
fn populate(dir: &PathBuf) -> TestResult {
    let mut store = Store::new(Disk::open(dir)?);
    let base = litze::Snapshot::new([("a.txt", "a\n"), ("b.txt", "b\n")]);
    let mut left = base.fork("left");
    left.write("a.txt", "left\n");
    let left = left.change();
    let mut right = base.fork("right");
    right.write("a.txt", "right\n");
    let right = right.change();
    let Err(ComposeError::Conflicts(conflicts)) = compose(&base, &[left.clone(), right.clone()])
    else {
        return Err("expected a conflict".into());
    };
    let decision = conflicts.first().ok_or("no conflict")?.choose("left")?;
    store.put_snapshot(&base)?;
    let revisions = [store.put_revision(&left)?, store.put_revision(&right)?];
    let decisions = [store.put_decision(&decision)?];
    let candidate = compose_with(&base, &[left, right], std::slice::from_ref(&decision))?;
    let check = Check::new("build", |_| Ok(()));
    store.publish(
        &candidate.check(&[&check]),
        base.tree_id(),
        &revisions,
        &decisions,
    )?;
    Ok(())
}

fn status(args: &[&str], dir: &PathBuf) -> std::io::Result<std::process::Output> {
    Command::new(SYNC).args(args).arg(dir).output()
}

fn hex(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

#[test]
fn every_version_form_prints_the_package_version() -> TestResult {
    let expected = format!("litze-sync {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V", "version"] {
        let out = Command::new(SYNC).arg(flag).output()?;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout)?, expected);
        assert_eq!(out.stderr, [0_u8; 0]);
    }
    let help = Command::new(SYNC).arg("--help").output()?;
    let help = String::from_utf8(help.stdout)?;
    assert!(help.contains("litze-sync status [--json] DIR"), "{help}");
    assert!(help.contains("litze-sync version"), "{help}");
    Ok(())
}

#[test]
fn json_status_lists_every_sorted_full_id() -> TestResult {
    let dir = fresh("populated")?;
    populate(&dir)?;
    let index = Store::new(Disk::open(&dir)?).rebuild()?;
    let out = status(&["status", "--json"], &dir)?;
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout)?;
    assert_eq!(text.lines().count(), 1, "{text}");
    let report: Value = serde_json::from_str(&text)?;
    assert!(text.starts_with("{\"version\":1,\"snapshots\":["), "{text}");
    let order = [
        "\"snapshots\"",
        "\"revisions\"",
        "\"decisions\"",
        "\"releases\"",
    ]
    .map(|key| text.find(key));
    assert!(
        order
            .windows(2)
            .all(|w| matches!(w, [Some(a), Some(b)] if a < b)),
        "{text}"
    );
    let ids = |list: Vec<String>| Value::from(list);
    assert_eq!(
        report,
        json!({
            "version": 1,
            "snapshots": ids(index.snapshots.iter().map(ToString::to_string).collect()),
            "revisions": ids(index.revisions.iter().map(ToString::to_string).collect()),
            "decisions": ids(index.decisions.iter().map(ToString::to_string).collect()),
            "releases": ids(index.releases.iter().map(ToString::to_string).collect()),
        })
    );
    for (key, count) in [
        ("snapshots", 1),
        ("revisions", 2),
        ("decisions", 1),
        ("releases", 1),
    ] {
        let list = report.get(key).and_then(Value::as_array).ok_or(key)?;
        assert_eq!(list.len(), count, "{key}");
        assert!(list.iter().all(hex), "{key}");
        let mut sorted = list.clone();
        sorted.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        assert_eq!(&sorted, list, "{key}");
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn text_status_is_unchanged() -> TestResult {
    let dir = fresh("text")?;
    populate(&dir)?;
    let index = Store::new(Disk::open(&dir)?).rebuild()?;
    let out = status(&["status"], &dir)?;
    assert!(out.status.success(), "{out:?}");
    let mut expected = String::from("Snapshots 1 | Revisions 2 | Decisions 1 | Releases 1\n");
    for release in &index.releases {
        writeln!(expected, "release {release}")?;
    }
    assert_eq!(String::from_utf8(out.stdout)?, expected);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn empty_store_reports_empty_lists() -> TestResult {
    let dir = fresh("empty")?;
    let out = status(&["status", "--json"], &dir)?;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout)?,
        json!({"version":1,"snapshots":[],"revisions":[],"decisions":[],"releases":[]})
    );
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn corrupt_store_fails_without_partial_output() -> TestResult {
    let dir = fresh("corrupt")?;
    populate(&dir)?;
    let index = Store::new(Disk::open(&dir)?).rebuild()?;
    let tree = index.snapshots.first().ok_or("no snapshot")?;
    fs::write(dir.join(format!("tree-{tree}")), b"{not json")?;
    for args in [&["status", "--json"][..], &["status"][..]] {
        let out = status(args, &dir)?;
        assert!(!out.status.success(), "{args:?}");
        assert_eq!(out.stdout, [0_u8; 0], "{args:?}: {out:?}");
        assert!(String::from_utf8(out.stderr)?.starts_with("litze-sync: "));
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn malformed_status_arguments_fail_without_output() -> TestResult {
    let dir = fresh("malformed")?;
    let missing = dir.join("missing");
    let path = dir.to_str().ok_or("path")?;
    let gone = missing.to_str().ok_or("path")?;
    for args in [
        vec!["status", "--json"],
        vec!["status", "--yaml", path],
        vec!["status", path, "--json"],
        vec!["status", "--json", path, path],
        vec!["status", "--json", gone],
        vec!["--version", "extra"],
    ] {
        let out = Command::new(SYNC).args(&args).output()?;
        assert!(!out.status.success(), "{args:?}");
        assert_eq!(out.stdout, [0_u8; 0], "{args:?}: {out:?}");
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}
