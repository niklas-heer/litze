//! Pinned manifests, immutable origins and a verified local blob cache.
//!
//! A [`Manifest`] lists every file of one tree with its identity, content
//! identity and size, so a view can list and stat files without fetching any
//! content. A [`Source`] serves manifests and blobs; [`Directory`] is a flat
//! origin on a local or mounted filesystem. A [`Cache`] keeps verified blobs
//! in a flat, dedicated directory and fetches only on a miss.
//!
//! Both directories hold only immutable, content-addressed files. Writers
//! stage bytes in a private file named `.litze-tmp-<32 hex>` created with
//! `create_new`, sync it, then rename it to its final name, so readers
//! never see partial bytes and concurrent installers publish identical
//! verified content.
//!
//! Errors follow the crate's convention: [`ErrorKind::NotConnected`] when the
//! origin or a known blob is unavailable, [`ErrorKind::InvalidData`] when
//! stored bytes or a manifest fail verification, and
//! [`ErrorKind::InvalidInput`] for an unsafe path.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use litze::{BlobId, FileId, Snapshot, TreeId, View};
use serde::{Deserialize, Serialize};

/// Longest path component, in bytes, that common filesystems accept.
const MAX_COMPONENT: usize = 255;
/// Prefix of a private staging file.
const STAGE_PREFIX: &str = ".litze-tmp-";
/// Attempts before giving up on finding an unused staging name.
const STAGE_ATTEMPTS: u32 = 16;
/// Prefix of a blob file in an origin.
const BLOB_PREFIX: &str = "blob-";
/// Prefix and suffix of a manifest file in an origin.
const TREE_PREFIX: &str = "tree-";
const TREE_SUFFIX: &str = ".json";

/// One file of a pinned tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// The file's identity.
    pub file: FileId,
    /// The identity of its content.
    pub blob: BlobId,
    /// The content's length in bytes.
    pub size: u64,
}

/// Every file of one tree, keyed by path, without content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// The tree these files make up.
    pub tree: TreeId,
    /// Files by canonical relative path.
    pub files: BTreeMap<String, Entry>,
}

impl Manifest {
    /// Describes `snapshot`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidInput`] when a path is unsafe to mount and
    /// [`ErrorKind::InvalidData`] when the files cannot form a valid
    /// manifest, such as a file below another file.
    pub fn from_snapshot(snapshot: &Snapshot) -> io::Result<Self> {
        let mut files = BTreeMap::new();
        for (path, file) in snapshot.files() {
            validate_path(path)?;
            let (Some(blob), Some(bytes)) = (snapshot.blob_id(path), snapshot.read(path)) else {
                return Err(invalid_data(format!(
                    "snapshot lost the content of {path:?}"
                )));
            };
            files.insert(
                path.to_owned(),
                Entry {
                    file,
                    blob,
                    size: length(bytes),
                },
            );
        }
        let manifest = Self {
            tree: snapshot.tree_id(),
            files,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// Checks that every path is canonical and safe, that no file sits where
    /// another file needs a directory, that file identities are unique and
    /// that the entries derive [`Self::tree`].
    ///
    /// # Errors
    ///
    /// [`ErrorKind::InvalidData`] naming the first violation.
    pub fn validate(&self) -> io::Result<()> {
        let mut seen = BTreeSet::new();
        for (path, entry) in &self.files {
            validate_path(path).map_err(|error| invalid_data(error.to_string()))?;
            for (at, _) in path.match_indices('/') {
                let ancestor = path.get(..at).unwrap_or_default();
                if self.files.contains_key(ancestor) {
                    return Err(invalid_data(format!(
                        "{path:?} lies below the file {ancestor:?}"
                    )));
                }
            }
            if !seen.insert(entry.file) {
                return Err(invalid_data(format!(
                    "{path:?} repeats file identity {}",
                    entry.file
                )));
            }
        }
        let derived = TreeId::from_entries(
            self.files
                .iter()
                .map(|(path, entry)| (path.as_str(), entry.file, entry.blob)),
        );
        if derived != self.tree {
            return Err(invalid_data(format!(
                "entries derive tree {derived}, not {}",
                self.tree
            )));
        }
        Ok(())
    }
}

/// Checks that `path` is a canonical, relative POSIX path: non-empty UTF-8
/// components of at most 255 bytes, separated by single slashes, without
/// `.`, `..` or NUL. Fails with [`ErrorKind::InvalidInput`].
pub(crate) fn validate_path(path: &str) -> io::Result<()> {
    let reason = if path.is_empty() {
        Some("is empty")
    } else {
        path.split('/').find_map(|component| {
            if component.is_empty() {
                Some("has an empty component")
            } else if component == "." || component == ".." {
                Some("has a relative component")
            } else if component.contains('\0') {
                Some("contains NUL")
            } else if component.len() > MAX_COMPONENT {
                Some("has a component longer than 255 bytes")
            } else {
                None
            }
        })
    };
    match reason {
        Some(reason) => Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("path {path:?} {reason}"),
        )),
        None => Ok(()),
    }
}

/// Where pinned manifests and their content come from.
pub trait Source: Send {
    /// The verified manifest of `tree`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::NotConnected`] when the source or the manifest is
    /// unavailable, [`ErrorKind::InvalidData`] when it fails verification.
    fn manifest(&self, tree: TreeId) -> io::Result<Manifest>;

    /// The verified content of `blob`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::NotConnected`] when the source or the blob is
    /// unavailable, [`ErrorKind::InvalidData`] when the bytes do not match.
    fn fetch(&self, blob: BlobId) -> io::Result<Vec<u8>>;
}

/// A flat origin directory of immutable blobs and tree manifests.
#[derive(Debug, Clone)]
pub struct Directory {
    root: PathBuf,
}

impl Directory {
    /// Opens the existing origin at `path`.
    ///
    /// # Errors
    ///
    /// When `path` does not exist or is not a directory.
    pub fn open(path: &Path) -> io::Result<Self> {
        require_dir(path)?;
        Ok(Self {
            root: fs::canonicalize(path)?,
        })
    }

    /// Stores every blob of `snapshot` and its manifest, then returns the
    /// manifest. Publishing the same snapshot again changes nothing, except
    /// that it replaces stored files that fail verification.
    ///
    /// # Errors
    ///
    /// As [`Manifest::from_snapshot`], or when writing fails.
    pub fn publish(&self, snapshot: &Snapshot) -> io::Result<Manifest> {
        let manifest = Manifest::from_snapshot(snapshot)?;
        for (path, entry) in &manifest.files {
            let bytes = snapshot
                .read(path)
                .ok_or_else(|| invalid_data(format!("snapshot lost the content of {path:?}")))?;
            let target = self.root.join(blob_name(entry.blob));
            install(&self.root, &target, bytes, |existing| {
                check_blob(entry.blob, existing)
            })?;
        }
        // A durable manifest must never point at an unsynced blob name.
        File::open(&self.root)?.sync_all()?;
        let json = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
        let target = self.root.join(tree_name(manifest.tree));
        install(&self.root, &target, &json, |existing| {
            if parse_manifest(manifest.tree, existing)? == manifest {
                Ok(())
            } else {
                Err(invalid_data(format!(
                    "stored manifest of tree {} differs",
                    manifest.tree
                )))
            }
        })?;
        File::open(&self.root)?.sync_all()?;
        Ok(manifest)
    }
}

impl Source for Directory {
    fn manifest(&self, tree: TreeId) -> io::Result<Manifest> {
        let bytes = read_stored(&self.root, &self.root.join(tree_name(tree)))?;
        parse_manifest(tree, &bytes)
    }

    fn fetch(&self, blob: BlobId) -> io::Result<Vec<u8>> {
        let bytes = read_stored(&self.root, &self.root.join(blob_name(blob)))?;
        check_blob(blob, &bytes)?;
        Ok(bytes)
    }
}

/// A dedicated directory of verified blobs, one immutable file each.
#[derive(Debug, Clone)]
pub struct Cache {
    root: PathBuf,
}

impl Cache {
    /// Opens the existing cache directory at `path`.
    ///
    /// # Errors
    ///
    /// When `path` does not exist or is not a directory.
    pub fn open(path: &Path) -> io::Result<Self> {
        require_dir(path)?;
        Ok(Self {
            root: fs::canonicalize(path)?,
        })
    }

    /// The content of `entry`. A cached copy is verified against the entry's
    /// identity and size. On a miss, or when the cached copy is corrupt,
    /// fetches from `source`, verifies and installs it. Offline reads leave a
    /// corrupt copy in place until it can be replaced or explicitly evicted.
    ///
    /// # Errors
    ///
    /// Without a source, [`ErrorKind::NotConnected`] for a miss and
    /// [`ErrorKind::InvalidData`] for a corrupt copy. With one,
    /// [`ErrorKind::NotConnected`] when it lacks the blob (also when it
    /// reports [`ErrorKind::NotFound`]) and [`ErrorKind::InvalidData`] when
    /// its bytes do not match the entry. Nothing unverified is installed.
    pub fn read(&self, entry: &Entry, source: Option<&dyn Source>) -> io::Result<Vec<u8>> {
        let target = self.root.join(format!("cached-{}", entry.blob));
        let corrupt = match read_regular(&target) {
            Ok(bytes) => match check_entry(entry, &bytes) {
                Ok(()) => return Ok(bytes),
                Err(error) => {
                    // A manifest's length is advisory. A bad length must not
                    // evict a valid blob shared by other pinned trees.
                    if BlobId::of(&bytes) == entry.blob {
                        return Err(error);
                    }
                    Some(error)
                }
            },
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let Some(source) = source else {
            return Err(corrupt.unwrap_or_else(|| {
                io::Error::new(
                    ErrorKind::NotConnected,
                    format!(
                        "blob {} is not cached and no source is connected",
                        entry.blob
                    ),
                )
            }));
        };
        let bytes = source.fetch(entry.blob).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                not_connected(format!("source has no blob {}: {error}", entry.blob))
            } else {
                error
            }
        })?;
        self.seed(entry, &bytes).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                not_connected("cache directory unavailable".to_string())
            } else {
                error
            }
        })?;
        Ok(bytes)
    }

    /// Keep a verified copy before dropping a private edit that restores
    /// the original file. A previous install may have missed its barrier.
    pub(crate) fn seed(&self, entry: &Entry, bytes: &[u8]) -> io::Result<()> {
        check_entry(entry, bytes)?;
        let target = self.root.join(format!("cached-{}", entry.blob));
        install(&self.root, &target, bytes, |existing| {
            check_entry(entry, existing)
        })?;
        File::open(&self.root)?.sync_all()
    }

    /// Removes the cached copy of `blob`, if any.
    ///
    /// # Errors
    ///
    /// When an existing copy cannot be removed.
    pub fn evict(&self, blob: BlobId) -> io::Result<()> {
        remove_if_present(&self.root.join(format!("cached-{blob}")))
    }
}

fn blob_name(blob: BlobId) -> String {
    format!("{BLOB_PREFIX}{blob}")
}

fn tree_name(tree: TreeId) -> String {
    format!("{TREE_PREFIX}{tree}{TREE_SUFFIX}")
}

fn length(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

fn invalid_data(message: String) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

fn not_connected(message: String) -> io::Error {
    io::Error::new(ErrorKind::NotConnected, message)
}

fn require_dir(path: &Path) -> io::Result<()> {
    if fs::metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::new(
            ErrorKind::NotADirectory,
            format!("{} is not a directory", path.display()),
        ))
    }
}

fn check_blob(blob: BlobId, bytes: &[u8]) -> io::Result<()> {
    let actual = BlobId::of(bytes);
    if actual == blob {
        Ok(())
    } else {
        Err(invalid_data(format!(
            "expected blob {blob}, found {actual}"
        )))
    }
}

fn check_entry(entry: &Entry, bytes: &[u8]) -> io::Result<()> {
    let size = length(bytes);
    if size != entry.size {
        return Err(invalid_data(format!(
            "blob {} has {size} bytes, expected {}",
            entry.blob, entry.size
        )));
    }
    check_blob(entry.blob, bytes)
}

fn parse_manifest(tree: TreeId, bytes: &[u8]) -> io::Result<Manifest> {
    let manifest: Manifest = serde_json::from_slice(bytes)
        .map_err(|error| invalid_data(format!("manifest of tree {tree}: {error}")))?;
    if manifest.tree != tree {
        return Err(invalid_data(format!(
            "manifest for tree {tree} names tree {}",
            manifest.tree
        )));
    }
    manifest.validate()?;
    Ok(manifest)
}

/// Reads a regular file. A missing file stays [`ErrorKind::NotFound`].
fn read_regular(path: &Path) -> io::Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(invalid_data(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let mut file = File::open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Reads a file from an origin, reporting a missing origin or file as
/// [`ErrorKind::NotConnected`].
fn read_stored(root: &Path, path: &Path) -> io::Result<Vec<u8>> {
    read_regular(path).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            if root.is_dir() {
                not_connected(format!("origin lacks {}", path.display()))
            } else {
                not_connected(format!("origin {} is unavailable", root.display()))
            }
        } else {
            error
        }
    })
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Atomically installs `bytes` at `target` inside `dir`. When `target`
/// already exists, `verify` checks the existing bytes instead; a corrupt
/// existing file is replaced.
fn install(
    dir: &Path,
    target: &Path,
    bytes: &[u8],
    verify: impl Fn(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    match read_regular(target) {
        Ok(existing) if verify(&existing).is_ok() => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    // Never unlink a stale observation: another writer could already have
    // repaired it. Every installer for this key supplies verified bytes.
    let stage = stage(dir, bytes)?;
    if let Err(error) = fs::rename(&stage, target) {
        let _ = fs::remove_file(stage);
        return Err(error);
    }
    Ok(())
}

/// Writes and syncs `bytes` to a fresh private staging file in `dir`.
fn stage(dir: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let mut attempts = 0;
    let (path, mut file) = loop {
        let path = dir.join(stage_name());
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => break (path, file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                attempts += 1;
                if attempts == STAGE_ATTEMPTS {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    };
    let written = file
        .write_all(bytes)
        .and_then(|()| file.flush())
        .and_then(|()| file.sync_all());
    match written {
        Ok(()) => Ok(path),
        Err(error) => {
            let _ = fs::remove_file(&path);
            Err(error)
        }
    }
}

/// A fresh staging name. The process id, a per-process counter, the clock
/// and per-process random hash keys make collisions unlikely; `create_new`
/// makes them harmless.
fn stage_name() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let mut name = String::from(STAGE_PREFIX);
    for half in 0..2_u8 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u8(half);
        hasher.write_u32(std::process::id());
        hasher.write_u64(count);
        hasher.write_u128(nanos);
        // Writing to a String cannot fail.
        let _ = write!(name, "{:016x}", hasher.finish());
    }
    name
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::validate_path;
    use std::io::ErrorKind;

    #[test]
    fn accepts_canonical_relative_paths() {
        for path in [
            "a",
            "a/b",
            "src/lib.rs",
            ".hidden",
            "a/...",
            "ü/ñ",
            &"x".repeat(255),
        ] {
            assert!(validate_path(path).is_ok(), "{path:?}");
        }
    }

    #[test]
    fn rejects_unsafe_paths() {
        let long = format!("a/{}", "x".repeat(256));
        for path in [
            "", "/a", "a/", "a//b", ".", "..", "a/./b", "a/../b", "../a", "a\0b", &long,
        ] {
            let error = validate_path(path).err().map(|error| error.kind());
            assert_eq!(error, Some(ErrorKind::InvalidInput), "{path:?}");
        }
    }
}
