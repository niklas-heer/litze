//! Exercise the client and the stdio peer as independent processes.

use litze::Snapshot;
use litze_store::{Disk, Store};
use std::{fs, path::Path, process::Command};

const SYNC: &str = env!("CARGO_BIN_EXE_litze-sync");

#[test]
fn two_processes_share_both_drafts_and_report_a_clean_retry()
-> Result<(), Box<dyn std::error::Error>> {
    let path =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("sync-cli-{}", std::process::id()));
    fs::create_dir(&path)?;
    let left = path.join("one store");
    let right = path.join("other store");
    let base = Snapshot::new([("file", "base")]);
    for (name, dir) in [("left", &left), ("right", &right)] {
        fs::create_dir(dir)?;
        let mut store = Store::new(Disk::open(dir)?);
        store.put_snapshot(&base)?;
        let mut draft = base.fork(name);
        draft.write("file", name);
        store.put_revision(&draft.change())?;
    }
    for count in [1, 0] {
        let run = Command::new(SYNC)
            .arg("local")
            .args([&left, &right])
            .output()?;
        assert!(run.status.success(), "{run:?}");
        let report = String::from_utf8(run.stdout)?;
        for verb in ["Sent", "Received"] {
            assert!(
                report.contains(&format!("{verb} {count} records")),
                "{report}"
            );
        }
    }
    let status = Command::new(SYNC).arg("status").arg(&right).output()?;
    assert!(status.status.success());
    assert!(
        String::from_utf8(status.stdout)?
            .contains("Snapshots 1 | Revisions 2 | Decisions 0 | Releases 0")
    );
    let a = Store::new(Disk::open(left)?).inventory()?;
    let b = Store::new(Disk::open(right)?).inventory()?;
    assert_eq!(a, b);
    assert_eq!(a.len(), 3);
    fs::remove_dir_all(path)?;
    Ok(())
}

#[test]
fn invalid_destinations_fail_before_starting_a_session() -> std::io::Result<()> {
    let root = env!("CARGO_TARGET_TMPDIR");
    for args in [
        vec!["local", root, root],
        vec!["ssh", root, "-option", "store"],
        vec!["ssh", root, "peer", "store with spaces"],
        vec!["ssh", root, "peer", ""],
    ] {
        let output = Command::new(SYNC).args(args).output()?;
        assert!(!output.status.success());
        assert_eq!(output.stdout, [0_u8; 0]);
    }
    Ok(())
}
