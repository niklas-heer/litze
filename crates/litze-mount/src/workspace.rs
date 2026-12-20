//! A pinned view with private, durable edits.
//!
//! The state directory is dedicated to one workspace and holds:
//!
//! - `lock`: held with an exclusive `flock` while a [`Workspace`] is open.
//! - `edits.json`: the overlay index, mapping each edited path to a blob or a
//!   tombstone. [`Workspace::create`] writes an empty one, so a missing index
//!   is reported as corrupt state rather than read as "no edits".
//! - `manifest.json`: the pinned manifest, written last by
//!   [`Workspace::create`]. Its presence marks the directory as a workspace.
//! - `blobs/<blob id>`: the private content the index refers to.
//! - `owner`: this workspace's opaque owner identity, the lowercase hex of a
//!   [`BlobId`] and a newline. [`Workspace::owner`] creates it on first use
//!   and never changes it afterwards.
//!
//! Every file is private to the owner (mode `0600`, directories `0700`) and
//! opened without following symbolic links.
//!
//! # Visibility and durability
//!
//! A change first writes and syncs any new private content, then atomically
//! replaces the index and syncs the state directory.
//!
//! - When a step before the index replacement fails, the change is neither
//!   visible nor persisted: the view and the files stay as they were.
//! - Once the index is replaced, the change is visible, in memory and to the
//!   next [`Workspace::open`], even when the final directory sync fails. The
//!   error is still returned, because the change may not survive a power
//!   loss. Private content the previous index used is kept until a later
//!   sync confirms the new index, and the next change or reopen retries the
//!   sync before collecting it.
//! - A successful return means the change is visible and durable.
//!
//! Dropping an edit that restores a pinned file first seeds the shared cache
//! with the verified original bytes, so a restored file stays readable
//! offline.
//!
//! # Held revisions
//!
//! A workspace holds the store revisions it still needs, so that
//! [`litze_store::collect`] keeps them. A hold is a pin in the store under the
//! workspace's owner identity: it lives in the store, not in the state
//! directory, and outlives the open [`Workspace`], its store handle and the
//! process. [`Workspace::save_checkpoint`] holds every revision it saves until
//! [`Workspace::unhold`] releases it explicitly.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::hash::{BuildHasher as _, Hasher as _};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use litze::{BlobId, Change, RevisionId, Snapshot, TreeId};
use litze_store::{Disk, Store};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg, OFlag};
use serde::{Deserialize, Serialize};

use crate::source::{Cache, Manifest, Source, validate_path};

const LOCK: &str = "lock";
const MANIFEST: &str = "manifest.json";
const EDITS: &str = "edits.json";
const BLOBS: &str = "blobs";
const OWNER: &str = "owner";
const TEMP_PREFIX: &str = ".litze-tmp-";
const TEMP_HEX: usize = 32;
const TEMP_ATTEMPTS: u32 = 16;
const FORMAT: u32 = 1;

/// The persisted overlay index.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    format: u32,
    tree: TreeId,
    edits: BTreeMap<String, Option<BlobId>>,
}

/// [`Index`] borrowing its edits, for writing.
#[derive(Serialize)]
struct IndexRef<'a> {
    format: u32,
    tree: TreeId,
    edits: &'a BTreeMap<String, Option<BlobId>>,
}

/// One path's change in a commit.
enum Update {
    /// Drop the edit: the path shows its pinned state again.
    Restore,
    /// Hide the pinned file.
    Tombstone,
    /// Show private content with its identity.
    Content(Vec<u8>, BlobId),
}

/// A pinned manifest with private edits, persisted in a dedicated state
/// directory and readable through a shared [`Cache`].
///
/// Only one `Workspace` can hold a state directory at a time, across
/// processes too. Directories are implicit: a directory exists while a
/// visible file lies below it. See the module documentation for when a
/// change is visible and when it is durable.
pub struct Workspace {
    state: PathBuf,
    manifest: Manifest,
    edits: BTreeMap<String, Option<Vec<u8>>>,
    /// The installed index, the identities of `edits`.
    index: BTreeMap<String, Option<BlobId>>,
    cache: Cache,
    source: Option<Box<dyn Source>>,
    /// Whether the installed index is known to be durable.
    durable: bool,
    /// Local counter for detecting an index switch during one operation.
    index_generation: u64,
    /// Whether `blobs/` exists and its creation is durable.
    blobs_ready: bool,
    /// The owner identity, once its file is known to be durable.
    owner: Option<BlobId>,
    _lock: Flock<File>,
}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workspace")
            .field("state", &self.state)
            .field("tree", &self.manifest.tree)
            .field("files", &self.manifest.files.len())
            .field("edits", &self.edits.len())
            .field("online", &self.source.is_some())
            .field("durable", &self.durable)
            .finish_non_exhaustive()
    }
}

impl Workspace {
    #[cfg(target_os = "linux")]
    pub(crate) const fn index_generation(&self) -> u64 {
        self.index_generation
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn state_dir(&self) -> &Path {
        &self.state
    }

    /// Pins `manifest` in the existing, dedicated directory `state`.
    ///
    /// # Errors
    ///
    /// Fails with `AlreadyExists` when `state` already holds a workspace,
    /// `DirectoryNotEmpty` when it holds anything else, `WouldBlock` when
    /// another workspace holds its lock, `InvalidData` when the manifest is
    /// invalid, and with the underlying error when it cannot be written.
    pub fn create(
        state: &Path,
        manifest: Manifest,
        cache: Cache,
        source: Option<Box<dyn Source>>,
    ) -> io::Result<Self> {
        manifest.validate()?;
        let state = canonical_dir(state)?;
        // Check before taking the lock, so a foreign directory gains no
        // lock file, and again under the lock against a racing creator.
        check_vacant(&state)?;
        let lock = lock(&state)?;
        check_vacant(&state)?;
        clean_temporaries(&state);

        let index = Index {
            format: FORMAT,
            tree: manifest.tree,
            edits: BTreeMap::new(),
        };
        let index = serde_json::to_vec_pretty(&index).map_err(io::Error::other)?;
        let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
        link_new(&state, EDITS, &index)?;
        let written = sync_dir(&state)
            .and_then(|()| link_new(&state, MANIFEST, &manifest_bytes))
            .and_then(|()| sync_dir(&state));
        if let Err(error) = written {
            // Both files are ours: this call created them under the lock.
            let _ = fs::remove_file(state.join(MANIFEST));
            let _ = fs::remove_file(state.join(EDITS));
            return Err(error);
        }
        Ok(Self {
            state,
            manifest,
            edits: BTreeMap::new(),
            index: BTreeMap::new(),
            cache,
            source,
            durable: true,
            index_generation: 0,
            blobs_ready: false,
            owner: None,
            _lock: lock,
        })
    }

    /// Reopens the workspace in `state` and validates what it finds.
    ///
    /// # Errors
    ///
    /// Fails with `NotFound` when `state` holds no workspace, `WouldBlock`
    /// when another workspace holds its lock and `InvalidData` when the
    /// persisted state is corrupt, incomplete or inconsistent.
    pub fn open(state: &Path, cache: Cache, source: Option<Box<dyn Source>>) -> io::Result<Self> {
        let state = canonical_dir(state)?;
        let manifest_path = state.join(MANIFEST);
        // A directory without a manifest is no workspace: leave it untouched.
        if !exists(&manifest_path)? {
            return Err(io::Error::new(
                ErrorKind::NotFound,
                format!("{} holds no workspace", state.display()),
            ));
        }
        let lock = lock(&state)?;
        let manifest: Manifest = read_json(&manifest_path)?;
        manifest.validate()?;
        let bytes = read_private(&state.join(EDITS)).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                invalid(format!("{EDITS} is missing"))
            } else {
                error
            }
        })?;
        let (index, edits) = load_edits(&state, &manifest, &bytes)?;
        clean_temporaries(&state);
        let mut workspace = Self {
            state,
            manifest,
            edits,
            index,
            cache,
            source,
            durable: false,
            index_generation: 0,
            blobs_ready: false,
            owner: None,
            _lock: lock,
        };
        workspace.check_consistent()?;
        // The index may come from a commit whose sync failed. Make it
        // durable before collecting content an older index used.
        let blobs = workspace.state.join(BLOBS);
        let has_blobs = is_real_dir(&blobs)?;
        let synced = if has_blobs { sync_dir(&blobs) } else { Ok(()) }
            .and_then(|()| sync_dir(&workspace.state));
        if synced.is_ok() {
            // This barrier also confirmed the owner name. A damaged owner
            // must still allow recovery of edits, so report errors only
            // when a hold operation actually needs the identity.
            if let Ok(owner) = workspace.stored_owner() {
                workspace.owner = owner;
            }
            workspace.durable = true;
            workspace.blobs_ready = has_blobs;
            workspace.collect_garbage();
        }
        Ok(workspace)
    }

    /// The pinned manifest.
    #[must_use]
    pub const fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The private overlay: written content, or `None` for a deleted base
    /// file. Paths are sorted.
    #[must_use]
    pub const fn edits(&self) -> &BTreeMap<String, Option<Vec<u8>>> {
        &self.edits
    }

    /// Every visible file path, sorted.
    #[must_use]
    pub fn paths(&self) -> Vec<String> {
        let mut paths: BTreeSet<&str> = self
            .manifest
            .files
            .keys()
            .filter(|path| !self.edits.contains_key(*path))
            .map(String::as_str)
            .collect();
        paths.extend(
            self.edits
                .iter()
                .filter(|(_, bytes)| bytes.is_some())
                .map(|(path, _)| path.as_str()),
        );
        paths.into_iter().map(str::to_string).collect()
    }

    /// The size of the file at `path`, without fetching its content.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for an invalid path, `IsADirectory` for a directory and
    /// `NotFound` when nothing is visible at `path`.
    pub fn size(&self, path: &str) -> io::Result<u64> {
        validate_path(path)?;
        match self.edits.get(path) {
            Some(Some(bytes)) => Ok(len(bytes)),
            Some(None) => Err(self.missing(path)),
            None => match self.manifest.files.get(path) {
                Some(entry) => Ok(entry.size),
                None => Err(self.missing(path)),
            },
        }
    }

    /// The content of the file at `path`. A pinned file that is not cached
    /// is fetched from the source.
    ///
    /// # Errors
    ///
    /// As [`Workspace::size`], plus `NotConnected` when the content is known
    /// but neither cached nor available, and `InvalidData` when it is corrupt.
    pub fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        validate_path(path)?;
        match self.edits.get(path) {
            Some(Some(bytes)) => Ok(bytes.clone()),
            Some(None) => Err(self.missing(path)),
            None => match self.manifest.files.get(path) {
                Some(entry) => self.cache.read(entry, self.source.as_deref()),
                None => Err(self.missing(path)),
            },
        }
    }

    /// Creates or replaces the whole file at `path`.
    ///
    /// Writing a pinned file's original content drops its edit, after
    /// seeding the shared cache with that content.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for an invalid path, `IsADirectory` when `path` is a
    /// directory, `NotADirectory` when one of its parents is a file, and the
    /// underlying error when the edit or the cache seed cannot be persisted.
    /// See the module documentation for what a failed sync leaves visible.
    pub fn write(&mut self, path: &str, bytes: &[u8]) -> io::Result<()> {
        validate_path(path)?;
        self.check_placeable(path)?;
        let update = self.content(path, bytes.to_vec(), BlobId::of(bytes))?;
        self.commit(vec![(path.to_string(), update)])
    }

    /// Deletes the file at `path`.
    ///
    /// # Errors
    ///
    /// `InvalidInput` for an invalid path, `IsADirectory` for a directory,
    /// `NotFound` when no file is visible at `path`, and the underlying error
    /// when the edit cannot be persisted.
    pub fn delete(&mut self, path: &str) -> io::Result<()> {
        validate_path(path)?;
        if !self.is_file(path) {
            return Err(self.missing(path));
        }
        let update = self.removal(path);
        self.commit(vec![(path.to_string(), update)])
    }

    /// Moves the file at `from` to `to` in one step, replacing a file at
    /// `to`. A pinned file that is not cached is fetched first.
    ///
    /// # Errors
    ///
    /// As [`Workspace::delete`] for `from` and [`Workspace::write`] for `to`,
    /// plus `NotConnected` when the content of `from` is unavailable.
    pub fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        validate_path(from)?;
        validate_path(to)?;
        if !self.is_file(from) {
            return Err(self.missing(from));
        }
        self.check_placeable(to)?;
        if from == to {
            return Ok(());
        }
        let (bytes, blob) = match (self.edits.get(from), self.index.get(from)) {
            (Some(Some(bytes)), Some(Some(blob))) => (bytes.clone(), *blob),
            _ => match self.manifest.files.get(from) {
                // The cache verifies the content against the entry.
                Some(entry) => (self.cache.read(entry, self.source.as_deref())?, entry.blob),
                None => return Err(self.missing(from)),
            },
        };
        let target = self.content(to, bytes, blob)?;
        let source = self.removal(from);
        self.commit(vec![(from.to_string(), source), (to.to_string(), target)])
    }

    /// Turns the private edits into a core [`Change`] named `name` against
    /// `base`, which must be the pinned tree.
    ///
    /// A rename appears as a delete and a write.
    ///
    /// # Errors
    ///
    /// `InvalidInput` when `base` is not the pinned tree.
    pub fn checkpoint(&self, base: &Snapshot, name: &str) -> io::Result<Change> {
        if base.tree_id() != self.manifest.tree {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "snapshot {} is not the pinned tree {}",
                    base.tree_id().short(),
                    self.manifest.tree.short()
                ),
            ));
        }
        let mut workspace = base.fork(name);
        for (path, edit) in &self.edits {
            match edit {
                Some(bytes) => workspace.write(path, bytes),
                None => workspace
                    .delete(path)
                    .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?,
            }
        }
        Ok(workspace.change())
    }

    /// This workspace's owner identity: unique, stable and opaque. The
    /// first call creates it durably in the state directory; later calls and
    /// reopened workspaces return the same identity.
    ///
    /// # Errors
    ///
    /// `InvalidData` when the stored identity is corrupt or not a regular
    /// file, and the underlying error when it cannot be written or synced.
    /// A failed call can be retried: it then confirms what an earlier
    /// attempt wrote instead of choosing another identity.
    pub fn owner(&mut self) -> io::Result<BlobId> {
        if let Some(owner) = self.owner {
            return Ok(owner);
        }
        let owner = if let Some(owner) = self.stored_owner()? {
            owner
        } else {
            let owner = fresh_owner(&self.state);
            match link_new(&self.state, OWNER, format!("{owner}\n").as_bytes()) {
                Ok(()) => owner,
                // The lock rules out another writer, but never replace
                // an identity that is already there.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => self
                    .stored_owner()?
                    .ok_or_else(|| invalid(format!("{OWNER} vanished")))?,
                Err(error) => return Err(error),
            }
        };
        // The file may come from an earlier attempt whose sync failed.
        fault("owner-sync")?;
        sync_dir(&self.state)?;
        self.owner = Some(owner);
        Ok(owner)
    }

    /// The stored owner identity, if one was created.
    fn stored_owner(&self) -> io::Result<Option<BlobId>> {
        if let Some(owner) = self.owner {
            return Ok(Some(owner));
        }
        let path = self.state.join(OWNER);
        let mut file = match open_private(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        // One 64-digit ID followed by a newline. Bound reads even on a
        // corrupt or sparse owner file.
        let mut bytes = [0; 65];
        if file.metadata()?.len() != bytes.len() as u64 {
            return Err(invalid(format!("{OWNER} has the wrong length")));
        }
        file.read_exact(&mut bytes)?;
        std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.strip_suffix('\n'))
            .and_then(|text| {
                text.parse::<BlobId>()
                    .ok()
                    .filter(|owner| owner.to_string() == text)
            })
            .map(Some)
            .ok_or_else(|| invalid(format!("{OWNER} is corrupt")))
    }

    /// Holds `revision` in `store` for this workspace, so that garbage
    /// collection keeps it until [`Workspace::unhold`] releases it. Holding a
    /// held revision again succeeds without change.
    ///
    /// # Errors
    ///
    /// [`litze_store::Error::InvalidInput`] when the revision is not based on
    /// the pinned tree, a store error when it is missing or invalid, and
    /// [`litze_store::Error::Io`] when the hold cannot be persisted.
    pub fn hold(
        &mut self,
        store: &mut Store<Disk>,
        revision: RevisionId,
    ) -> Result<(), litze_store::Error> {
        store.pin_revision_with(revision, |change| {
            if change.base_tree() != self.manifest.tree {
                return Err(litze_store::Error::InvalidInput {
                    reason: "the revision is not based on the pinned tree",
                });
            }
            Ok(self.owner()?)
        })
    }

    /// Releases this workspace's hold on `revision`. Releasing a revision
    /// that is not held succeeds without change. Other workspaces' holds
    /// stay.
    ///
    /// # Errors
    ///
    /// A store error when the hold cannot be removed durably, and
    /// `InvalidData` as [`litze_store::Error::Io`] for a corrupt owner.
    pub fn unhold(
        &mut self,
        store: &mut Store<Disk>,
        revision: RevisionId,
    ) -> Result<(), litze_store::Error> {
        // Without an identity, this workspace never held anything.
        let Some(owner) = self.stored_owner()? else {
            return Ok(());
        };
        store.unpin_revision(owner, revision)
    }

    /// The revisions this workspace holds in `store`, sorted.
    ///
    /// # Errors
    ///
    /// A store error when the holds cannot be read, and `InvalidData` as
    /// [`litze_store::Error::Io`] for a corrupt owner.
    pub fn held(&self, store: &Store<Disk>) -> Result<Vec<RevisionId>, litze_store::Error> {
        let Some(owner) = self.stored_owner()? else {
            return Ok(Vec::new());
        };
        store.pinned_revisions(owner)
    }

    /// Checkpoints the private edits as a revision named `name` on the
    /// pinned tree, stores it in `store` and holds it for this workspace.
    /// Saving the same edits again returns the same revision.
    ///
    /// The store handle keeps garbage collection out between storing and
    /// holding, so a successful return means the revision is stored and
    /// held. After a failure the revision may be stored without a hold;
    /// retrying completes it.
    ///
    /// # Errors
    ///
    /// [`litze_store::Error::Io`] for a workspace or write failure, and a
    /// store error when the pinned tree is missing or invalid in `store`.
    pub fn save_checkpoint(
        &mut self,
        store: &mut Store<Disk>,
        name: &str,
    ) -> Result<RevisionId, litze_store::Error> {
        // Settle the identity first, so a failure here stores nothing.
        let owner = self.owner()?;
        let base = store.snapshot(self.manifest.tree)?;
        let change = self.checkpoint(&base, name)?;
        store.put_pinned_revision(owner, &change)
    }

    /// The update that shows `bytes` at `path`. Content that restores the
    /// pinned file drops the edit, once the cache holds a verified copy.
    fn content(&self, path: &str, bytes: Vec<u8>, blob: BlobId) -> io::Result<Update> {
        match self.manifest.files.get(path) {
            Some(entry) if entry.blob == blob && entry.size == len(&bytes) => {
                self.cache.seed(entry, &bytes)?;
                Ok(Update::Restore)
            }
            _ => Ok(Update::Content(bytes, blob)),
        }
    }

    /// The update that hides the file at `path`.
    fn removal(&self, path: &str) -> Update {
        if self.manifest.files.contains_key(path) {
            Update::Tombstone
        } else {
            Update::Restore
        }
    }

    fn is_file(&self, path: &str) -> bool {
        match self.edits.get(path) {
            Some(edit) => edit.is_some(),
            None => self.manifest.files.contains_key(path),
        }
    }

    fn is_dir(&self, path: &str) -> bool {
        let prefix = format!("{path}/");
        let below = |path: &&String| path.starts_with(&prefix);
        self.manifest
            .files
            .range::<String, _>(&prefix..)
            .map(|(path, _)| path)
            .take_while(below)
            .any(|path| self.is_file(path))
            || self
                .edits
                .range::<String, _>(&prefix..)
                .take_while(|(path, _)| below(path))
                .any(|(_, edit)| edit.is_some())
    }

    /// The error for a path that holds no visible file.
    fn missing(&self, path: &str) -> io::Error {
        self.check_placeable(path).err().unwrap_or_else(|| {
            io::Error::new(ErrorKind::NotFound, format!("{path} does not exist"))
        })
    }

    /// Whether a file may be written at `path` without colliding with a
    /// directory or with a file in place of a parent.
    fn check_placeable(&self, path: &str) -> io::Result<()> {
        if self.is_dir(path) {
            return Err(io::Error::new(
                ErrorKind::IsADirectory,
                format!("{path} is a directory"),
            ));
        }
        for (index, _) in path.match_indices('/') {
            let parent = path.get(..index).unwrap_or_default();
            if self.is_file(parent) {
                return Err(io::Error::new(
                    ErrorKind::NotADirectory,
                    format!("{parent} is a file, not a directory"),
                ));
            }
        }
        Ok(())
    }

    /// Checks that the restored overlay forms a valid view.
    fn check_consistent(&self) -> io::Result<()> {
        for (path, edit) in &self.edits {
            if edit.is_some() {
                self.check_placeable(path)
                    .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
            }
        }
        Ok(())
    }

    /// Persists `updates`, installs them once the index is replaced and
    /// collects unused content once that index is durable.
    fn commit(&mut self, updates: Vec<(String, Update)>) -> io::Result<()> {
        let live: BTreeSet<BlobId> = self.index.values().flatten().copied().collect();
        let mut index = self.index.clone();
        let mut fresh: BTreeMap<BlobId, &[u8]> = BTreeMap::new();
        for (path, update) in &updates {
            match update {
                Update::Restore => {
                    index.remove(path);
                }
                Update::Tombstone => {
                    index.insert(path.clone(), None);
                }
                Update::Content(bytes, blob) => {
                    if !live.contains(blob) {
                        fresh.insert(*blob, bytes);
                    }
                    index.insert(path.clone(), Some(*blob));
                }
            }
        }
        if index == self.index && self.durable {
            return Ok(());
        }

        // Content the index will need, synced before the index names it.
        // Content not yet live is always rewritten, so a retry after a
        // failed sync never trusts an unsynced file.
        if !fresh.is_empty() {
            let blobs = self.ensure_blobs()?;
            for (blob, bytes) in &fresh {
                store_blob(&blobs, *blob, bytes)?;
            }
            fault("blobs-sync")?;
            sync_dir(&blobs)?;
        }

        let bytes = serde_json::to_vec_pretty(&IndexRef {
            format: FORMAT,
            tree: self.manifest.tree,
            edits: &index,
        })
        .map_err(io::Error::other)?;
        let temp = write_temp(&self.state, &bytes)?;
        if let Err(error) = fs::rename(&temp, self.state.join(EDITS)) {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }

        // The new index is in place: the view must follow it now, whatever
        // the sync below reports.
        self.index_generation = self.index_generation.wrapping_add(1);
        self.index = index;
        for (path, update) in updates {
            match update {
                Update::Restore => {
                    self.edits.remove(&path);
                }
                Update::Tombstone => {
                    self.edits.insert(path, None);
                }
                Update::Content(bytes, _) => {
                    self.edits.insert(path, Some(bytes));
                }
            }
        }
        self.durable = false;
        fault("index-sync")?;
        sync_dir(&self.state)?;
        self.durable = true;
        self.collect_garbage();
        Ok(())
    }

    /// The private content directory, created durably on first use.
    fn ensure_blobs(&mut self) -> io::Result<PathBuf> {
        let blobs = self.state.join(BLOBS);
        if !self.blobs_ready {
            match DirBuilder::new().mode(0o700).create(&blobs) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            if !is_real_dir(&blobs)? {
                return Err(io::Error::new(
                    ErrorKind::NotADirectory,
                    format!("{} is not a directory", blobs.display()),
                ));
            }
            sync_dir(&self.state)?;
            self.blobs_ready = true;
        }
        Ok(blobs)
    }

    /// Removes private content the durable index no longer refers to, and
    /// temporaries of this workspace. Best effort.
    fn collect_garbage(&self) {
        if !self.durable {
            return;
        }
        let live: BTreeSet<BlobId> = self.index.values().flatten().copied().collect();
        let blobs = self.state.join(BLOBS);
        if !is_real_dir(&blobs).unwrap_or(false) {
            return;
        }
        let Ok(entries) = fs::read_dir(&blobs) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let stale = is_temp_name(name)
                || name
                    .parse::<BlobId>()
                    .is_ok_and(|blob| !live.contains(&blob) && blob.to_string() == name);
            if stale && entry.file_type().is_ok_and(|kind| kind.is_file()) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn len(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message.into())
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether `path` is a directory itself, not a link to one.
fn is_real_dir(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.is_dir()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Resolves `state` to its canonical path, which must be a directory.
fn canonical_dir(state: &Path) -> io::Result<PathBuf> {
    let state = fs::canonicalize(state)?;
    if fs::metadata(&state)?.is_dir() {
        Ok(state)
    } else {
        Err(io::Error::new(
            ErrorKind::NotADirectory,
            format!("{} is not a directory", state.display()),
        ))
    }
}

/// Checks that `state` holds nothing but a lock and temporaries of an
/// earlier attempt.
fn check_vacant(state: &Path) -> io::Result<()> {
    if exists(&state.join(MANIFEST))? || exists(&state.join(EDITS))? {
        return Err(io::Error::new(
            ErrorKind::AlreadyExists,
            format!("{} already holds a workspace", state.display()),
        ));
    }
    for entry in fs::read_dir(state)? {
        let entry = entry?;
        let name = entry.file_name();
        let ours = name
            .to_str()
            .is_some_and(|name| name == LOCK || is_temp_name(name));
        if !ours || !entry.file_type()?.is_file() {
            return Err(io::Error::new(
                ErrorKind::DirectoryNotEmpty,
                format!(
                    "{} is not empty: {}",
                    state.display(),
                    name.to_string_lossy()
                ),
            ));
        }
    }
    Ok(())
}

/// Options that refuse to follow a symbolic link in the last component.
fn no_follow(options: &mut OpenOptions) -> &mut OpenOptions {
    options.custom_flags(OFlag::O_NOFOLLOW.bits())
}

fn symlink_error(error: io::Error, path: &Path) -> io::Error {
    if error.raw_os_error() == Some(Errno::ELOOP as i32) {
        invalid(format!("{} is a symbolic link", path.display()))
    } else {
        error
    }
}

/// Takes the exclusive lock on the canonical directory `state`.
fn lock(state: &Path) -> io::Result<Flock<File>> {
    let path = state.join(LOCK);
    let file = no_follow(
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600),
    )
    .open(&path)
    .map_err(|error| symlink_error(error, &path))?;
    if !file.metadata()?.is_file() {
        return Err(invalid(format!("{} is not a regular file", path.display())));
    }
    Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_, errno)| {
        if errno == Errno::EWOULDBLOCK {
            io::Error::new(
                ErrorKind::WouldBlock,
                format!("{} is open in another workspace", state.display()),
            )
        } else {
            io::Error::from(errno)
        }
    })
}

/// Refuse symbolic links and avoid blocking on a FIFO before checking its type.
fn open_private(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)
        .map_err(|error| symlink_error(error, path))?;
    if !file.metadata()?.is_file() {
        return Err(invalid(format!("{} is not a regular file", path.display())));
    }
    Ok(file)
}

fn read_private(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = open_private(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> io::Result<T> {
    let bytes = read_private(path)?;
    serde_json::from_slice(&bytes)
        .map_err(|error| invalid(format!("{} is corrupt: {error}", path.display())))
}

type Loaded = (
    BTreeMap<String, Option<BlobId>>,
    BTreeMap<String, Option<Vec<u8>>>,
);

fn load_edits(state: &Path, manifest: &Manifest, bytes: &[u8]) -> io::Result<Loaded> {
    let index: Index = serde_json::from_slice(bytes)
        .map_err(|error| invalid(format!("{EDITS} is corrupt: {error}")))?;
    if index.format != FORMAT {
        return Err(invalid(format!(
            "{EDITS} has unknown format {}",
            index.format
        )));
    }
    if index.tree != manifest.tree {
        return Err(invalid(format!("{EDITS} belongs to another tree")));
    }
    let blobs = state.join(BLOBS);
    if index.edits.values().any(Option::is_some) && !is_real_dir(&blobs)? {
        return Err(invalid(format!("{BLOBS} is missing or not a directory")));
    }
    let mut edits = BTreeMap::new();
    for (path, blob) in &index.edits {
        validate_path(path).map_err(|error| invalid(format!("{EDITS}: {error}")))?;
        let value = match blob {
            Some(blob) => {
                let bytes = read_private(&blobs.join(blob.to_string())).map_err(|error| {
                    if error.kind() == ErrorKind::NotFound {
                        invalid(format!("private content for {path} is missing"))
                    } else {
                        error
                    }
                })?;
                if BlobId::of(&bytes) != *blob {
                    return Err(invalid(format!("private content for {path} is corrupt")));
                }
                Some(bytes)
            }
            None if manifest.files.contains_key(path) => None,
            None => return Err(invalid(format!("tombstone for unpinned path {path}"))),
        };
        edits.insert(path.clone(), value);
    }
    Ok((index.edits, edits))
}

/// Stores `bytes` as `blobs/<blob>`. The caller syncs `blobs` afterwards.
fn store_blob(blobs: &Path, blob: BlobId, bytes: &[u8]) -> io::Result<()> {
    let temp = write_temp(blobs, bytes)?;
    if let Err(error) = fs::rename(&temp, blobs.join(blob.to_string())) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

/// Creates `dir/name` holding `bytes`, never replacing an existing file.
fn link_new(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temp = write_temp(dir, bytes)?;
    let linked = fs::hard_link(&temp, dir.join(name));
    let _ = fs::remove_file(&temp);
    linked
}

/// Writes `bytes` durably to a fresh, private temporary file in `dir`.
fn write_temp(dir: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let mut attempts = 0;
    let (path, mut file) = loop {
        let path = dir.join(temp_name());
        let opened =
            no_follow(OpenOptions::new().write(true).create_new(true).mode(0o600)).open(&path);
        match opened {
            Ok(file) => break (path, file),
            // Someone else's file: pick another name, never remove it.
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                attempts += 1;
                if attempts == TEMP_ATTEMPTS {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    };
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    match written {
        Ok(()) => Ok(path),
        Err(error) => {
            // This call created the file, so removing it is safe.
            let _ = fs::remove_file(&path);
            Err(error)
        }
    }
}

/// A fresh temporary name: the prefix and 32 hex digits from the process
/// id, a counter, the clock and per-process random hash keys.
fn temp_name() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let mut name = String::from(TEMP_PREFIX);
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

/// A fresh owner identity. Not a secret: it only has to be unique, so it
/// mixes per-process random hash keys, the process, a counter, the clock and
/// the state directory.
fn fresh_owner(state: &Path) -> BlobId {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let mut seed = Vec::new();
    for part in 0..4_u8 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u8(part);
        hasher.write_u32(std::process::id());
        hasher.write_u64(count);
        hasher.write_u128(nanos);
        seed.extend_from_slice(&hasher.finish().to_le_bytes());
    }
    seed.extend_from_slice(&std::process::id().to_le_bytes());
    seed.extend_from_slice(&count.to_le_bytes());
    seed.extend_from_slice(&nanos.to_le_bytes());
    seed.extend_from_slice(state.as_os_str().as_encoded_bytes());
    BlobId::of(&seed)
}

fn is_temp_name(name: &str) -> bool {
    name.strip_prefix(TEMP_PREFIX).is_some_and(|rest| {
        rest.len() == TEMP_HEX
            && rest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Removes temporaries a crashed writer of this workspace left behind. The
/// caller holds the lock, so no other writer can own them. Only names in
/// this module's exact temporary format are touched.
fn clean_temporaries(state: &Path) {
    let Ok(entries) = fs::read_dir(state) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry.file_name().to_str().is_some_and(is_temp_name);
        if ours && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
thread_local! {
    static FAULT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Fails once at the armed fault point, in unit tests only.
#[cfg(test)]
fn fault(point: &str) -> io::Result<()> {
    if FAULT.with(|armed| armed.get() == Some(point)) {
        FAULT.with(|armed| armed.set(None));
        return Err(io::Error::other(format!("injected failure at {point}")));
    }
    Ok(())
}

#[cfg(not(test))]
#[allow(clippy::unnecessary_wraps)]
#[inline]
const fn fault(_point: &str) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{BLOBS, EDITS, FAULT, OWNER, Workspace};
    use crate::source::{Cache, Directory};
    use litze::{BlobId, Snapshot};
    use std::io;
    use std::path::PathBuf;

    fn fresh(name: &str) -> io::Result<PathBuf> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../scratch/workspace-unit")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["origin", "cache", "state"] {
            std::fs::create_dir_all(dir.join(sub))?;
        }
        Ok(dir)
    }

    fn arm(point: &'static str) {
        FAULT.with(|armed| armed.set(Some(point)));
    }

    #[test]
    fn failed_index_sync_keeps_view_on_disk_and_defers_gc() -> io::Result<()> {
        let root = fresh("index-sync")?;
        let base = Snapshot::new([("a.txt", "base\n")]);
        let manifest = Directory::open(&root.join("origin"))?.publish(&base)?;
        let cache = Cache::open(&root.join("cache"))?;
        let state = root.join("state");
        let mut workspace = Workspace::create(&state, manifest, cache.clone(), None)?;
        workspace.write("a.txt", b"one")?;
        let old = state.join(BLOBS).join(BlobId::of(b"one").to_string());
        assert!(old.exists());

        arm("index-sync");
        assert!(workspace.write("a.txt", b"two").is_err());
        // The index was replaced, so the view follows it.
        assert_eq!(workspace.read("a.txt")?, b"two");
        let index = std::fs::read_to_string(state.join(EDITS))?;
        assert!(index.contains(&BlobId::of(b"two").to_string()));
        // Unconfirmed: content of the previous index survives.
        assert!(old.exists(), "collected before the index was durable");

        // A failure before the index changes leaves everything as it was.
        arm("blobs-sync");
        assert!(workspace.write("b.txt", b"never").is_err());
        assert!(!workspace.edits().contains_key("b.txt"));
        assert!(old.exists());

        // The next confirmed commit collects it.
        workspace.write("c.txt", b"three")?;
        assert!(!old.exists());
        drop(workspace);
        let workspace = Workspace::open(&state, cache, None)?;
        assert_eq!(workspace.read("a.txt")?, b"two");
        assert_eq!(workspace.read("c.txt")?, b"three");
        assert!(!workspace.edits().contains_key("b.txt"));
        Ok(())
    }

    #[test]
    fn owner_retry_after_failed_sync_keeps_the_written_identity() -> io::Result<()> {
        let root = fresh("owner-sync")?;
        let base = Snapshot::new([("a.txt", "base\n")]);
        let manifest = Directory::open(&root.join("origin"))?.publish(&base)?;
        let cache = Cache::open(&root.join("cache"))?;
        let state = root.join("state");
        let mut workspace = Workspace::create(&state, manifest, cache.clone(), None)?;
        arm("owner-sync");
        assert!(workspace.owner().is_err());
        let written = std::fs::read_to_string(state.join(OWNER))?;
        let owner = workspace.owner()?;
        assert_eq!(
            written,
            format!("{owner}\n"),
            "a retry confirms, never replaces"
        );
        drop(workspace);
        let mut workspace = Workspace::open(&state, cache, None)?;
        assert_eq!(
            workspace.owner,
            Some(owner),
            "open already synced the owner"
        );
        assert_eq!(workspace.owner()?, owner);
        Ok(())
    }

    #[test]
    fn reopen_after_failed_sync_restores_the_installed_index() -> io::Result<()> {
        let root = fresh("reopen-sync")?;
        let base = Snapshot::new([("a.txt", "base\n")]);
        let manifest = Directory::open(&root.join("origin"))?.publish(&base)?;
        let cache = Cache::open(&root.join("cache"))?;
        let state = root.join("state");
        let mut workspace = Workspace::create(&state, manifest, cache.clone(), None)?;
        workspace.write("a.txt", b"one")?;
        arm("index-sync");
        assert!(workspace.write("a.txt", b"two").is_err());
        let edits = workspace.edits().clone();
        drop(workspace);
        let workspace = Workspace::open(&state, cache, None)?;
        assert_eq!(workspace.edits(), &edits);
        assert!(
            !state
                .join(BLOBS)
                .join(BlobId::of(b"one").to_string())
                .exists(),
            "reopen syncs, then collects"
        );
        Ok(())
    }
}
