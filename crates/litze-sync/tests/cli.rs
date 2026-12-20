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

#[test]
fn holds_are_local_and_a_peer_can_restore_a_collected_revision()
-> Result<(), Box<dyn std::error::Error>> {
    const NONE: [litze::RevisionId; 0] = [];
    let path =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("sync-gc-{}", std::process::id()));
    fs::create_dir(&path)?;
    let source = path.join("source");
    let peer = path.join("peer");
    fs::create_dir(&source)?;
    fs::create_dir(&peer)?;
    let base = Snapshot::new([("file", "base")]);
    let mut draft = base.fork("offline");
    draft.write("file", "older");
    let revision = draft.change();
    let owner = litze::BlobId::of(b"reviewer");
    let id = {
        let mut store = Store::new(Disk::open(&source)?);
        store.put_snapshot(&base)?;
        let id = store.put_revision(&revision)?;
        store.pin_revision(owner, id)?;
        id
    };
    let exchange = || -> std::io::Result<()> {
        let run = Command::new(SYNC)
            .arg("local")
            .args([&source, &peer])
            .output()?;
        assert!(run.status.success(), "{run:?}");
        Ok(())
    };
    exchange()?;
    {
        let store = Store::new(Disk::open(&peer)?);
        assert_eq!(store.pinned_revisions(owner)?, NONE);
        assert_eq!(store.revision(id)?, revision);
    }
    assert_eq!(litze_store::collect(&peer, &[id], true)?.eligible, [id]);
    assert_eq!(Store::new(Disk::open(&peer)?).rebuild()?.revisions, NONE);
    assert_eq!(litze_store::collect(&source, &[id], true)?.protected, [id]);
    exchange()?;
    let restored = Store::new(Disk::open(&peer)?);
    assert_eq!(restored.revision(id)?, revision);
    assert_eq!(restored.pinned_revisions(owner)?, NONE);
    assert_eq!(
        Store::new(Disk::open(&source)?).pinned_revisions(owner)?,
        [id]
    );
    fs::remove_dir_all(path)?;
    Ok(())
}
