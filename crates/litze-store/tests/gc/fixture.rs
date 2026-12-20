//! Shared helpers for the collection tests: scratch directories, drafts,
//! pin names and an exact picture of a store directory.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use litze::{BlobId, Change, Check, RevisionId, Snapshot};
use litze_store::{Disk, Error, Store};

/// Prefix of the local pin links the contract defines.
pub const PIN_PREFIX: &str = ".litze-pin-";

/// A fresh, empty directory under Cargo's per-target scratch space,
/// replacing what an earlier run left there.
pub fn fresh(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("litze-gc-{name}"));
    match fs::remove_dir_all(&dir) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => panic!("{err}"),
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Opens a store handle. Drop it before collecting.
pub fn open(dir: &Path) -> Store<Disk> {
    Store::new(Disk::open(dir).unwrap())
}

/// The stable owner identity of a workspace in these tests.
pub fn owner(label: &str) -> BlobId {
    BlobId::of(label.as_bytes())
}

/// A revision identity that no record in these tests can have.
pub fn unknown(fill: u8) -> RevisionId {
    RevisionId::from_bytes([fill; 32])
}

pub fn draft(base: &Snapshot, name: &str, path: &str, content: &str) -> Change {
    let mut workspace = base.fork(name);
    workspace.write(path, content);
    workspace.change()
}

pub fn pass() -> Check {
    Check::new("pass", |_| Ok(()))
}

pub fn revision_name(id: RevisionId) -> String {
    format!("revision-{id}")
}

pub fn revision_path(dir: &Path, id: RevisionId) -> PathBuf {
    dir.join(revision_name(id))
}

pub fn pin_name(owner: BlobId, revision: RevisionId) -> String {
    format!("{PIN_PREFIX}{owner}-{revision}")
}

/// Logical length of a stored revision record.
pub fn record_len(dir: &Path, id: RevisionId) -> u64 {
    fs::symlink_metadata(revision_path(dir, id)).unwrap().len()
}

/// What one directory entry is, precisely enough to notice any change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    File { bytes: Vec<u8>, dev: u64, ino: u64 },
    Link(PathBuf),
    Dir,
}

/// Every entry of `dir` by name. Two equal listings mean nothing was
/// created, removed, replaced or rewritten.
pub fn listing(dir: &Path) -> BTreeMap<String, Entry> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).unwrap();
        let kind = if meta.file_type().is_symlink() {
            Entry::Link(fs::read_link(&path).unwrap())
        } else if meta.is_dir() {
            Entry::Dir
        } else {
            Entry::File {
                bytes: fs::read(&path).unwrap(),
                dev: meta.dev(),
                ino: meta.ino(),
            }
        };
        entries.insert(entry.file_name().into_string().unwrap(), kind);
    }
    entries
}

/// Whether a store call failed only because another handle holds the lock.
pub fn would_block<T>(result: &Result<T, Error>) -> bool {
    matches!(result, Err(Error::Io(err)) if err.kind() == ErrorKind::WouldBlock)
}

/// Sorted, deduplicated copy.
pub fn sorted(ids: impl IntoIterator<Item = RevisionId>) -> Vec<RevisionId> {
    let mut ids: Vec<_> = ids.into_iter().collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}
