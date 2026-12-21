//! Litze composes independent changes made against one immutable, shared
//! snapshot.
//!
//! - A [`Snapshot`] is an immutable map from path to bytes. Cloning it is
//!   cheap: every clone shares the same files.
//! - [`Snapshot::fork`] opens a private [`Workspace`] in constant time. A
//!   workspace stores only its own edits on top of the shared base.
//! - [`Workspace::change`] freezes those edits into an immutable [`Change`].
//! - [`compose`] combines several changes made against the same base into a
//!   temporary [`Candidate`]. It never picks a winner: when two changes
//!   disagree about a file, it returns every [`Conflict`] in a deterministic
//!   order instead. [`compose_with`] applies explicit, reusable
//!   [`Resolution`]s. [`compose_text`] additionally combines different text
//!   edits of the same file where they do not overlap.
//! - [`verify`] runs caller-defined [`Check`]s against any [`View`], so a
//!   change can pass alone and the combined candidate can still be rejected.
//!
//! Every file has a [`FileId`] that survives [`Workspace::rename`], so a
//! content edit follows a file that another change moved. Snapshots,
//! revisions, candidates, conflicts and decisions have stable 256-bit
//! identities derived from a versioned canonical encoding (see [`id`]).
//!
//! ```
//! use litze::{compose, verify, Check, Snapshot, View};
//!
//! let base = Snapshot::new([("retry", "attempts = 2"), ("http", "timeout = 2")]);
//!
//! let mut a = base.fork("agent-a");
//! a.write("retry", "attempts = 3");
//! let mut b = base.fork("agent-b");
//! b.write("http", "timeout = 3");
//!
//! let candidate = compose(&base, &[a.change(), b.change()]).unwrap();
//! assert_eq!(candidate.read_str("retry"), Some("attempts = 3"));
//! assert_eq!(candidate.read_str("http"), Some("timeout = 3"));
//! assert_eq!(base.read_str("retry"), Some("attempts = 2"));
//!
//! let check = Check::new("both-raised", |view| {
//!     if view.read_str("retry") == Some("attempts = 3") && view.read_str("http") == Some("timeout = 3") {
//!         Err("both values were raised".to_string())
//!     } else {
//!         Ok(())
//!     }
//! });
//! assert!(verify(&a, &[&check]).passed());
//! assert!(!verify(&candidate, &[&check]).passed());
//! ```

pub mod diagnosis;
pub mod id;
mod inspect;
mod merge;
pub mod record;
pub mod text;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

pub use id::{
    BlobId, CandidateId, ChangeId, ConflictId, DecisionId, EvidenceId, FileId, RevisionId, TreeId,
};
pub use inspect::TextDiff;
pub use record::{Content, RecordError, ResolutionRecord, RevisionRecord, SnapshotRecord};

use id::{Encoder, context, tag};

/// Immutable file content, shared between snapshots, workspaces and candidates.
pub type Blob = Arc<[u8]>;

/// Compact content fingerprint of a [`Snapshot`], for display.
///
/// It covers paths and bytes only, so equal files give equal fingerprints
/// whatever their history. Use [`Snapshot::tree_id`] for the full identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SnapshotId(u64);

impl SnapshotId {
    /// The raw 64-bit value.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Display for SnapshotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

/// Read access shared by snapshots, workspaces and candidates.
pub trait View {
    /// The bytes stored at `path`, or `None` when the path does not exist.
    fn read(&self, path: &str) -> Option<&[u8]>;

    /// The content at `path` as UTF-8, or `None` when it is missing or not UTF-8.
    fn read_str(&self, path: &str) -> Option<&str> {
        self.read(path)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
    }

    /// Every existing path, in sorted order.
    fn paths(&self) -> Vec<&str>;
}

/// One file inside a snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stored {
    file: FileId,
    blob_id: BlobId,
    blob: Blob,
}

/// An immutable set of files. Cloning shares the underlying data.
#[derive(Clone)]
pub struct Snapshot {
    id: SnapshotId,
    tree: TreeId,
    files: Arc<BTreeMap<Arc<str>, Stored>>,
}

impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        self.tree == other.tree
    }
}

impl Eq for Snapshot {}

impl Snapshot {
    /// Builds a snapshot from `(path, content)` pairs. A later duplicate path
    /// replaces an earlier one. Each file's identity derives from its path,
    /// so rebuilding the same files yields the same identities.
    pub fn new<I, P, B>(files: I) -> Self
    where
        I: IntoIterator<Item = (P, B)>,
        P: AsRef<str>,
        B: AsRef<[u8]>,
    {
        let files: BTreeMap<Arc<str>, Stored> = files
            .into_iter()
            .map(|(path, content)| {
                let path = path.as_ref();
                let content = content.as_ref();
                (
                    Arc::from(path),
                    Stored {
                        file: FileId::root(path),
                        blob_id: BlobId::of(content),
                        blob: Blob::from(content),
                    },
                )
            })
            .collect();
        Self::from_stored(files)
    }

    fn from_stored(files: BTreeMap<Arc<str>, Stored>) -> Self {
        let mut content = Encoder::new(context::CONTENT);
        content.count(tag::COUNT, files.len());
        for (path, stored) in &files {
            content
                .str(tag::PATH, path)
                .bytes(tag::BLOB, stored.blob_id.as_bytes());
        }
        let fingerprint = content.digest();
        let mut first = [0_u8; 8];
        first.copy_from_slice(fingerprint.get(..8).unwrap_or(&[0; 8]));
        Self {
            id: SnapshotId(u64::from_le_bytes(first)),
            tree: TreeId::from_entries(
                files
                    .iter()
                    .map(|(path, stored)| (path.as_ref(), stored.file, stored.blob_id)),
            ),
            files: Arc::new(files),
        }
    }

    /// This snapshot's content fingerprint (paths and bytes only).
    #[must_use]
    pub const fn id(&self) -> SnapshotId {
        self.id
    }

    /// This snapshot's full identity: paths, file identities and content.
    #[must_use]
    pub const fn tree_id(&self) -> TreeId {
        self.tree
    }

    /// The identity of the file at `path`.
    #[must_use]
    pub fn file_id(&self, path: &str) -> Option<FileId> {
        self.files.get(path).map(|stored| stored.file)
    }

    /// The content identity of the file at `path`.
    #[must_use]
    pub fn blob_id(&self, path: &str) -> Option<BlobId> {
        self.files.get(path).map(|stored| stored.blob_id)
    }

    /// Every path with its file identity, sorted by path.
    pub fn files(&self) -> impl Iterator<Item = (&str, FileId)> {
        self.files
            .iter()
            .map(|(path, stored)| (path.as_ref(), stored.file))
    }

    /// Number of files.
    #[must_use]
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Whether the snapshot holds no files.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Opens a private workspace on this snapshot. Constant time: the base is
    /// shared, not copied.
    #[must_use]
    pub fn fork(&self, name: impl Into<String>) -> Workspace {
        Workspace {
            name: Arc::from(name.into()),
            base: self.clone(),
            edits: BTreeMap::new(),
            moves: BTreeMap::new(),
            moved_in: BTreeMap::new(),
        }
    }

    /// Whether `other` shares this snapshot's storage instead of a copy.
    #[must_use]
    pub fn shares_storage_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.files, &other.files)
    }

    fn stored(&self, path: &str) -> Option<&Stored> {
        self.files.get(path)
    }

    fn has(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }
}

impl View for Snapshot {
    fn read(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(|stored| stored.blob.as_ref())
    }

    fn paths(&self) -> Vec<&str> {
        self.files.keys().map(AsRef::as_ref).collect()
    }
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("id", &self.id)
            .field("tree", &self.tree)
            .field("files", &self.files.len())
            .finish()
    }
}

/// One path-level edit relative to a base snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    /// Create or replace the file with this content.
    Write(Blob),
    /// Remove the file.
    Delete,
}

impl Edit {
    /// Whether this edit removes the path.
    #[must_use]
    pub const fn is_delete(&self) -> bool {
        matches!(self, Self::Delete)
    }
}

/// Error from a workspace edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceError {
    /// The path does not exist in the workspace view.
    Missing {
        /// The requested path.
        path: String,
    },
    /// The rename target already exists in the workspace view.
    Exists {
        /// The requested target.
        path: String,
    },
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { path } => write!(f, "cannot delete {path}: it does not exist"),
            Self::Exists { path } => write!(f, "cannot rename onto {path}: it already exists"),
        }
    }
}

impl std::error::Error for WorkspaceError {}

/// A private, writable view of a shared snapshot. Only edits are stored.
#[derive(Clone, Debug)]
pub struct Workspace {
    name: Arc<str>,
    base: Snapshot,
    edits: BTreeMap<Arc<str>, Edit>,
    /// Base path of a renamed base file → its current path.
    moves: BTreeMap<Arc<str>, Arc<str>>,
    /// Current path of a renamed base file → its base path.
    moved_in: BTreeMap<Arc<str>, Arc<str>>,
}

impl Workspace {
    /// The name given at [`Snapshot::fork`].
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The shared snapshot this workspace started from.
    #[must_use]
    pub const fn base(&self) -> &Snapshot {
        &self.base
    }

    /// Whether the base file at `path` still lives at `path`.
    fn at_home(&self, path: &str) -> bool {
        self.base.has(path) && !self.moves.contains_key(path) && !self.moved_in.contains_key(path)
    }

    /// Drops a write that restores a home file's base content.
    fn normalize(&mut self, path: &str) {
        if self.at_home(path)
            && matches!(self.edits.get(path), Some(Edit::Write(blob)) if self.base.read(path) == Some(blob.as_ref()))
        {
            self.edits.remove(path);
        }
    }

    fn current_blob(&self, path: &str) -> Option<Blob> {
        match self.edits.get(path) {
            Some(Edit::Write(blob)) => Some(Arc::clone(blob)),
            Some(Edit::Delete) => None,
            None => self
                .base
                .stored(path)
                .map(|stored| Arc::clone(&stored.blob)),
        }
    }

    /// Writes `content` to `path`. Writing the base content back drops the edit.
    pub fn write(&mut self, path: impl AsRef<str>, content: impl AsRef<[u8]>) {
        let path = path.as_ref();
        let content = content.as_ref();
        if self.at_home(path) && self.base.read(path) == Some(content) {
            self.edits.remove(path);
        } else {
            self.edits
                .insert(Arc::from(path), Edit::Write(Blob::from(content)));
        }
    }

    /// Deletes `path`. Deleting a renamed file deletes that file.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceError::Missing`] when the path does not exist in
    /// this workspace's view.
    pub fn delete(&mut self, path: impl AsRef<str>) -> Result<(), WorkspaceError> {
        let path = path.as_ref();
        if self.read(path).is_none() {
            return Err(WorkspaceError::Missing {
                path: path.to_string(),
            });
        }
        if let Some(source) = self.moved_in.remove(path) {
            self.moves.remove(&source);
            self.normalize(&source);
        }
        if self.base.has(path) {
            self.edits.insert(Arc::from(path), Edit::Delete);
        } else {
            self.edits.remove(path);
        }
        Ok(())
    }

    /// Moves the file at `from` to `to`, keeping its identity. A content edit
    /// another change makes to the same file follows it during composition.
    /// Renaming a file back to its base path restores it.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceError::Missing`] when `from` does not exist and
    /// [`WorkspaceError::Exists`] when `to` already exists.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), WorkspaceError> {
        let Some(blob) = self.current_blob(from) else {
            return Err(WorkspaceError::Missing {
                path: from.to_string(),
            });
        };
        if from == to {
            return Ok(());
        }
        if self.read(to).is_some() {
            return Err(WorkspaceError::Exists {
                path: to.to_string(),
            });
        }
        let origin = if let Some(source) = self.moved_in.remove(from) {
            self.moves.remove(&source);
            Some(source)
        } else if self.at_home(from) {
            Some(Arc::from(from))
        } else {
            None
        };
        if self.base.has(from) {
            self.edits.insert(Arc::from(from), Edit::Delete);
        } else {
            self.edits.remove(from);
        }
        let target: Arc<str> = Arc::from(to);
        match origin {
            Some(source) if *source == *to => {
                self.edits.insert(target, Edit::Write(blob));
                self.normalize(to);
            }
            Some(source) => {
                self.moves.insert(Arc::clone(&source), Arc::clone(&target));
                self.moved_in.insert(Arc::clone(&target), source);
                self.edits.insert(target, Edit::Write(blob));
            }
            None => {
                self.edits.insert(target, Edit::Write(blob));
            }
        }
        Ok(())
    }

    /// Discards any private edit to `path`, restoring the base view. A
    /// rename that involves `path` is undone.
    pub fn revert(&mut self, path: impl AsRef<str>) {
        let path = path.as_ref();
        if let Some(target) = self.moves.remove(path) {
            self.moved_in.remove(&target);
            if self.base.has(&target) {
                self.edits.insert(target, Edit::Delete);
            } else {
                self.edits.remove(&target);
            }
        }
        if let Some(source) = self.moved_in.remove(path) {
            self.moves.remove(&source);
            if matches!(self.edits.get(&source), Some(Edit::Delete)) {
                self.edits.remove(&source);
            } else {
                self.normalize(&source);
            }
        }
        self.edits.remove(path);
    }

    /// The private edits, sorted by path. A rename appears as a delete of
    /// the old path and a write of the new one; see [`Workspace::renames`].
    pub fn edits(&self) -> impl Iterator<Item = (&str, &Edit)> {
        self.edits.iter().map(|(path, edit)| (path.as_ref(), edit))
    }

    /// Renamed base files as `(base path, current path)`, sorted by base path.
    pub fn renames(&self) -> impl Iterator<Item = (&str, &str)> {
        self.moves
            .iter()
            .map(|(from, to)| (from.as_ref(), to.as_ref()))
    }

    /// Identity-level edits, sorted by file identity.
    fn ops(&self) -> Vec<FileOp> {
        let tree = self.base.tree;
        let mut ops = Vec::with_capacity(self.edits.len());
        for (source, target) in &self.moves {
            let (Some(stored), Some(Edit::Write(blob))) =
                (self.base.stored(source), self.edits.get(target))
            else {
                continue;
            };
            ops.push(FileOp {
                file: stored.file,
                from: Some(Arc::clone(source)),
                to: Some(Arc::clone(target)),
                content: (blob != &stored.blob).then(|| (Arc::clone(blob), BlobId::of(blob))),
            });
        }
        for (path, edit) in &self.edits {
            if self.moved_in.contains_key(path) {
                if let Some(stored) = self
                    .base
                    .stored(path)
                    .filter(|_| !self.moves.contains_key(path))
                {
                    ops.push(FileOp::deleted(stored.file, path));
                }
                continue;
            }
            match (self.base.stored(path), self.moves.contains_key(path), edit) {
                (Some(stored), false, Edit::Delete) => ops.push(FileOp::deleted(stored.file, path)),
                (Some(stored), false, Edit::Write(blob)) => {
                    if blob != &stored.blob {
                        ops.push(FileOp {
                            file: stored.file,
                            from: Some(Arc::clone(path)),
                            to: Some(Arc::clone(path)),
                            content: Some((Arc::clone(blob), BlobId::of(blob))),
                        });
                    }
                }
                (_, _, Edit::Write(blob)) => ops.push(FileOp {
                    file: FileId::created(tree, path),
                    from: None,
                    to: Some(Arc::clone(path)),
                    content: Some((Arc::clone(blob), BlobId::of(blob))),
                }),
                (_, _, Edit::Delete) => {}
            }
        }
        ops.sort_unstable_by_key(|op| op.file);
        ops
    }

    /// Freezes the current edits into an immutable change.
    #[must_use]
    pub fn change(&self) -> Change {
        Change::build(
            Arc::clone(&self.name),
            self.base.clone(),
            self.edits.clone(),
            self.moves.clone(),
            self.ops(),
        )
    }
}

impl View for Workspace {
    fn read(&self, path: &str) -> Option<&[u8]> {
        overlay_read(&self.base, &self.edits, path)
    }

    fn paths(&self) -> Vec<&str> {
        overlay_paths(&self.base, &self.edits)
    }
}

/// What one change does to one file identity.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileOp {
    file: FileId,
    /// Base path, or `None` for a file the change created.
    from: Option<Arc<str>>,
    /// Final path, or `None` when the change deleted the file.
    to: Option<Arc<str>>,
    /// New content, or `None` when the content is unchanged.
    content: Option<(Blob, BlobId)>,
}

impl FileOp {
    fn deleted(file: FileId, path: &Arc<str>) -> Self {
        Self {
            file,
            from: Some(Arc::clone(path)),
            to: None,
            content: None,
        }
    }
}

impl ChangeId {
    fn derive(base: TreeId, name: &str) -> Self {
        Self::from_bytes(
            Encoder::new(context::CHANGE)
                .bytes(tag::TREE, base.as_bytes())
                .str(tag::NAME, name)
                .digest(),
        )
    }
}

impl RevisionId {
    fn derive(change: ChangeId, ops: &[FileOp]) -> Self {
        let mut encoder = Encoder::new(context::REVISION);
        encoder
            .bytes(tag::CHANGE, change.as_bytes())
            .count(tag::COUNT, ops.len());
        for op in ops {
            encoder.bytes(tag::FILE, op.file.as_bytes());
            match &op.from {
                Some(path) => encoder.str(tag::FROM, path),
                None => encoder.bytes(tag::NONE, &[]),
            };
            match &op.to {
                Some(path) => encoder.str(tag::TO, path),
                None => encoder.bytes(tag::DELETED, &[]),
            };
            match &op.content {
                Some((_, blob)) => encoder.bytes(tag::BLOB, blob.as_bytes()),
                None => encoder.bytes(tag::UNCHANGED, &[]),
            };
        }
        Self::from_bytes(encoder.digest())
    }
}

/// An immutable set of edits, named after its workspace, made against one base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    name: Arc<str>,
    base: Snapshot,
    edits: Arc<BTreeMap<Arc<str>, Edit>>,
    moves: Arc<BTreeMap<Arc<str>, Arc<str>>>,
    ops: Arc<[FileOp]>,
    goal: ChangeId,
    revision: RevisionId,
}

impl Change {
    fn build(
        name: Arc<str>,
        base: Snapshot,
        edits: BTreeMap<Arc<str>, Edit>,
        moves: BTreeMap<Arc<str>, Arc<str>>,
        ops: Vec<FileOp>,
    ) -> Self {
        let goal = ChangeId::derive(base.tree, &name);
        let revision = RevisionId::derive(goal, &ops);
        Self {
            name,
            base,
            edits: Arc::new(edits),
            moves: Arc::new(moves),
            ops: ops.into(),
            goal,
            revision,
        }
    }

    /// The workspace name this change came from.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The snapshot this change was made against.
    #[must_use]
    pub const fn base(&self) -> SnapshotId {
        self.base.id
    }

    /// The full identity of the snapshot this change was made against.
    #[must_use]
    pub const fn base_tree(&self) -> TreeId {
        self.base.tree
    }

    /// The identity of this change's goal: base tree plus workspace name.
    #[must_use]
    pub const fn change_id(&self) -> ChangeId {
        self.goal
    }

    /// The identity of this exact revision: goal plus every file-level edit,
    /// including renames. Stable across processes and reconstruction.
    #[must_use]
    pub const fn revision_id(&self) -> RevisionId {
        self.revision
    }

    /// The edits, sorted by path.
    pub fn edits(&self) -> impl Iterator<Item = (&str, &Edit)> {
        self.edits.iter().map(|(path, edit)| (path.as_ref(), edit))
    }

    /// Renamed base files as `(base path, new path)`, sorted by base path.
    pub fn renames(&self) -> impl Iterator<Item = (&str, &str)> {
        self.moves
            .iter()
            .map(|(from, to)| (from.as_ref(), to.as_ref()))
    }

    /// Whether the change edits nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }
}

/// How two or more changes disagree about one file or path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConflictKind {
    /// The file exists in the base and changes wrote different content.
    EditEdit,
    /// The path is missing from the base and changes created different content.
    AddAdd,
    /// At least one change deleted the file and another wrote it.
    DeleteEdit,
    /// Changes moved the same file to different paths.
    RenameRename,
    /// At least one change deleted the file and another only moved it.
    DeleteRename,
    /// Different files would end up at the same path.
    Collision,
}

impl ConflictKind {
    const fn code(self) -> u8 {
        match self {
            Self::EditEdit => 1,
            Self::AddAdd => 2,
            Self::DeleteEdit => 3,
            Self::RenameRename => 4,
            Self::DeleteRename => 5,
            Self::Collision => 6,
        }
    }
}

impl fmt::Display for ConflictKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::EditEdit => "edit/edit",
            Self::AddAdd => "add/add",
            Self::DeleteEdit => "delete/edit",
            Self::RenameRename => "rename/rename",
            Self::DeleteRename => "delete/rename",
            Self::Collision => "path collision",
        })
    }
}

/// One file or path on which the selected changes disagree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// The contested path: the file's base path, or the path that several
    /// files would occupy for a [`ConflictKind::Collision`].
    pub path: String,
    /// The kind of disagreement.
    pub kind: ConflictKind,
    /// Every change touching the file with its resulting content, sorted by
    /// name. A side that only renamed shows the unchanged content.
    pub sides: Vec<(String, Edit)>,
    id: ConflictId,
    base: TreeId,
    file: Option<FileId>,
    moves: Vec<(String, String)>,
    revisions: Vec<RevisionId>,
    occupants: Vec<Option<FileId>>,
}

impl Conflict {
    /// This conflict's identity: base, kind, contested file or path and
    /// every participating revision.
    #[must_use]
    pub const fn id(&self) -> ConflictId {
        self.id
    }

    /// The contested file, or `None` for a path collision.
    #[must_use]
    pub const fn file(&self) -> Option<FileId> {
        self.file
    }

    /// Sides that moved the file, as `(change name, new path)`.
    #[must_use]
    pub fn moves(&self) -> &[(String, String)] {
        &self.moves
    }

    /// The revision behind each side, in side order.
    #[must_use]
    pub fn revisions(&self) -> &[RevisionId] {
        &self.revisions
    }

    /// The file each side places at the path, in side order. Only set for
    /// a [`ConflictKind::Collision`].
    #[must_use]
    pub fn occupants(&self) -> &[Option<FileId>] {
        &self.occupants
    }

    /// Records the decision to take side `name`'s version.
    ///
    /// For a file conflict the chosen side's version wins every disputed
    /// aspect (deletion, path, content); undisputed edits from other sides
    /// still apply. For a collision the chosen side's file takes the path: a
    /// losing new file is not added, a losing moved file stays at its base
    /// path and a losing file already at its base path is deleted.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError`] when no side or more than one side has that
    /// name.
    pub fn choose(&self, name: &str) -> Result<Resolution, ResolveError> {
        self.choose_side(name, None)
    }

    /// Select which of a contributor's files should occupy a contested path.
    /// Use the corresponding entry from [`Self::occupants`].
    ///
    /// # Errors
    ///
    /// Returns [`ResolveError`] if the file does not belong to this side.
    pub fn choose_file(&self, name: &str, file: FileId) -> Result<Resolution, ResolveError> {
        self.choose_side(name, Some(file))
    }

    fn choose_side(&self, name: &str, file: Option<FileId>) -> Result<Resolution, ResolveError> {
        let mut matches = self
            .sides
            .iter()
            .zip(self.revisions.iter().zip(&self.occupants))
            .filter(|((side, _), (_, occupant))| {
                side == name && (file.is_none() || **occupant == file)
            })
            .map(|(_, pair)| pair);
        let Some((&chosen, &occupant)) = matches.next() else {
            return Err(ResolveError::UnknownSide {
                name: name.to_string(),
            });
        };
        if matches.any(|(_, &other)| other != occupant) {
            return Err(ResolveError::Ambiguous {
                name: name.to_string(),
            });
        }
        let mut participants = self.revisions.clone();
        participants.sort_unstable();
        participants.dedup();
        Ok(Resolution::new(
            self.id,
            self.base,
            chosen,
            occupant,
            name.to_string(),
            participants,
        ))
    }
}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<&str> = self.sides.iter().map(|(name, _)| name.as_str()).collect();
        names.dedup();
        write!(
            f,
            "{} conflict on {} between {}",
            self.kind,
            self.path,
            names.join(", ")
        )
    }
}

/// Why [`Conflict::choose`] could not record a decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// No side has this name.
    UnknownSide {
        /// The requested name.
        name: String,
    },
    /// The name places more than one file in a collision.
    Ambiguous {
        /// The requested name.
        name: String,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSide { name } => write!(f, "no side named {name} in this conflict"),
            Self::Ambiguous { name } => {
                write!(f, "{name} places several files in this collision")
            }
        }
    }
}

impl std::error::Error for ResolveError {}

/// A reusable decision about one conflict.
///
/// It is bound to the exact base, the conflict and every participating
/// revision. It keeps applying when unrelated changes join the selection and
/// stops applying when any participant is replaced by a new revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    decision: DecisionId,
    conflict: ConflictId,
    base: TreeId,
    chosen: RevisionId,
    occupant: Option<FileId>,
    side: String,
    participants: Vec<RevisionId>,
}

impl DecisionId {
    fn derive(
        conflict: ConflictId,
        base: TreeId,
        chosen: RevisionId,
        occupant: Option<FileId>,
        side: &str,
        participants: &[RevisionId],
    ) -> Self {
        let mut encoder = Encoder::new(context::DECISION);
        encoder
            .bytes(tag::CONFLICT, conflict.as_bytes())
            .bytes(tag::TREE, base.as_bytes())
            .bytes(tag::REVISION, chosen.as_bytes())
            .str(tag::NAME, side)
            .count(tag::COUNT, participants.len());
        for participant in participants {
            encoder.bytes(tag::REVISION, participant.as_bytes());
        }
        match occupant {
            Some(file) => encoder.bytes(tag::FILE, file.as_bytes()),
            None => encoder.bytes(tag::NONE, &[]),
        };
        Self::from_bytes(encoder.digest())
    }
}

impl Resolution {
    fn new(
        conflict: ConflictId,
        base: TreeId,
        chosen: RevisionId,
        occupant: Option<FileId>,
        side: String,
        participants: Vec<RevisionId>,
    ) -> Self {
        Self {
            decision: DecisionId::derive(conflict, base, chosen, occupant, &side, &participants),
            conflict,
            base,
            chosen,
            occupant,
            side,
            participants,
        }
    }

    /// This decision's identity.
    #[must_use]
    pub const fn id(&self) -> DecisionId {
        self.decision
    }

    /// The conflict it decides.
    #[must_use]
    pub const fn conflict(&self) -> ConflictId {
        self.conflict
    }

    /// The base tree the conflict arose on.
    #[must_use]
    pub const fn base(&self) -> TreeId {
        self.base
    }

    /// The chosen side's revision.
    #[must_use]
    pub const fn chosen(&self) -> RevisionId {
        self.chosen
    }

    /// The chosen contributor's name. Composition checks it together with
    /// the exact revision and, for a path collision, the selected file.
    #[must_use]
    pub fn side(&self) -> &str {
        &self.side
    }

    /// Every participating revision, sorted. Pass this decision to
    /// [`compose_with`] only when all of them are selected.
    #[must_use]
    pub fn participants(&self) -> &[RevisionId] {
        &self.participants
    }

    /// Whether every participant is among `changes`.
    #[must_use]
    pub fn applies_to(&self, changes: &[Change]) -> bool {
        self.participants
            .iter()
            .all(|revision| changes.iter().any(|change| change.revision == *revision))
    }
}

/// Why a [`Resolution`] passed to [`compose_with`] was not used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StaleReason {
    /// It was decided on a different base.
    OtherBase,
    /// No conflict in this composition matches it: a participant changed,
    /// was not selected, or the conflict no longer arises.
    NoSuchConflict,
}

/// A decision that did not apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleResolution {
    /// The decision.
    pub decision: DecisionId,
    /// The conflict it decided.
    pub conflict: ConflictId,
    /// Why it did not apply.
    pub reason: StaleReason,
}

/// Why [`compose`] could not build a candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposeError {
    /// No changes were selected.
    Empty,
    /// Two selected changes share a name.
    DuplicateChange {
        /// The repeated name.
        name: String,
    },
    /// A change was made against a different snapshot.
    BaseMismatch {
        /// The change's name.
        change: String,
        /// The base passed to [`compose`].
        expected: SnapshotId,
        /// The base the change was made against.
        found: SnapshotId,
    },
    /// Changes disagree; sorted by path, never resolved automatically.
    Conflicts(Vec<Conflict>),
    /// Two different decisions were given for one conflict.
    DuplicateResolution {
        /// The conflict.
        conflict: ConflictId,
    },
    /// A decision names a side that does not take part in its conflict.
    InvalidResolution {
        /// The decision.
        decision: DecisionId,
    },
    /// Decisions that matched no conflict. Nothing is applied silently.
    StaleResolutions(Vec<StaleResolution>),
}

impl fmt::Display for ComposeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("no changes selected"),
            Self::DuplicateChange { name } => write!(f, "change {name} was selected twice"),
            Self::BaseMismatch {
                change,
                expected,
                found,
            } if expected == found => write!(
                f,
                "change {change} has a different base tree despite matching content fingerprint {found}"
            ),
            Self::BaseMismatch {
                change,
                expected,
                found,
            } => write!(f, "change {change} is based on {found}, not {expected}"),
            Self::Conflicts(conflicts) => {
                write!(f, "{} conflict(s)", conflicts.len())?;
                for conflict in conflicts {
                    write!(f, "; {conflict}")?;
                }
                Ok(())
            }
            Self::DuplicateResolution { conflict } => {
                write!(
                    f,
                    "conflict {} has more than one decision",
                    conflict.short()
                )
            }
            Self::InvalidResolution { decision } => {
                write!(
                    f,
                    "decision {} names no side of its conflict",
                    decision.short()
                )
            }
            Self::StaleResolutions(stale) => {
                write!(f, "{} decision(s) no longer apply", stale.len())?;
                for item in stale {
                    let reason = match item.reason {
                        StaleReason::OtherBase => "made on another base",
                        StaleReason::NoSuchConflict => "no matching conflict",
                    };
                    write!(f, "; {}: {reason}", item.decision.short())?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ComposeError {}

/// A temporary combination of changes on top of a shared base.
///
/// It stores only the combined edits. Use [`Candidate::materialize`] to turn
/// it into a new snapshot once it is accepted.
#[derive(Clone, Debug)]
pub struct Candidate {
    id: CandidateId,
    base: Snapshot,
    changes: Vec<Arc<str>>,
    revisions: Vec<RevisionId>,
    decisions: Vec<DecisionId>,
    edits: BTreeMap<Arc<str>, Edit>,
    /// Every written file with its identity, sorted by file ID for text inspection.
    placed: Vec<(Arc<str>, Stored)>,
}

impl CandidateId {
    /// Identifies a baseline verification with no selected changes or decisions.
    /// This does not create a release or make an empty merge valid.
    #[must_use]
    pub fn for_snapshot(snapshot: &Snapshot) -> Self {
        Self::derive(snapshot.tree_id(), &[], &[])
    }

    fn derive(base: TreeId, revisions: &[RevisionId], decisions: &[DecisionId]) -> Self {
        Self::from_bytes(
            Self::encode_inputs(context::CANDIDATE, base, revisions, decisions).digest(),
        )
    }

    fn encode_inputs(
        context: &'static str,
        base: TreeId,
        revisions: &[RevisionId],
        decisions: &[DecisionId],
    ) -> Encoder {
        let mut sorted = revisions.to_vec();
        sorted.sort_unstable();
        let mut encoder = Encoder::new(context);
        encoder
            .bytes(tag::TREE, base.as_bytes())
            .count(tag::COUNT, sorted.len());
        for revision in &sorted {
            encoder.bytes(tag::REVISION, revision.as_bytes());
        }
        encoder.count(tag::COUNT, decisions.len());
        for decision in decisions {
            encoder.bytes(tag::DECISION, decision.as_bytes());
        }
        encoder
    }

    /// Identity of a candidate in which [`compose_text`] combined text.
    /// `combined` lists each combined file as `(final path, file, merged
    /// content)`, sorted by file identity.
    fn derive_text(
        base: TreeId,
        revisions: &[RevisionId],
        decisions: &[DecisionId],
        combined: &[(&str, FileId, BlobId)],
    ) -> Self {
        let mut encoder = Self::encode_inputs(context::TEXT_CANDIDATE, base, revisions, decisions);
        encoder.count(tag::COUNT, combined.len());
        for (path, file, blob) in combined {
            encoder
                .bytes(tag::FILE, file.as_bytes())
                .str(tag::PATH, path)
                .bytes(tag::BLOB, blob.as_bytes());
        }
        Self::from_bytes(encoder.digest())
    }
}

impl Candidate {
    /// This candidate's identity: base tree, selected revisions and applied
    /// decisions. Independent of selection order. When [`compose_text`]
    /// combined text, it also binds each combined file's path, file and
    /// content identity under a separate derivation context.
    #[must_use]
    pub const fn id(&self) -> CandidateId {
        self.id
    }

    /// The shared base.
    #[must_use]
    pub const fn base(&self) -> &Snapshot {
        &self.base
    }

    /// Names of the composed changes, sorted by name.
    pub fn changes(&self) -> impl Iterator<Item = &str> {
        self.changes.iter().map(AsRef::as_ref)
    }

    /// Composed changes as `(name, revision)`, sorted by name.
    pub fn revisions(&self) -> impl Iterator<Item = (&str, RevisionId)> {
        self.changes
            .iter()
            .map(AsRef::as_ref)
            .zip(self.revisions.iter().copied())
    }

    /// Decisions that were applied, sorted.
    #[must_use]
    pub fn decisions(&self) -> &[DecisionId] {
        &self.decisions
    }

    /// The combined edits, sorted by path.
    pub fn edits(&self) -> impl Iterator<Item = (&str, &Edit)> {
        self.edits.iter().map(|(path, edit)| (path.as_ref(), edit))
    }

    /// Run checks once and bind their results to this exact candidate.
    /// An empty check list never authorizes acceptance.
    #[must_use]
    pub fn check(&self, checks: &[&Check]) -> CheckedCandidate<'_> {
        CheckedCandidate {
            candidate: self,
            verdict: verify(self, checks),
        }
    }

    /// Build a preview without enforcing checks. This copies the path index
    /// once and shares file contents. Use [`CheckedCandidate::accept`] to
    /// require successful checks.
    #[must_use]
    pub fn materialize(&self) -> Snapshot {
        let mut files = (*self.base.files).clone();
        for (path, edit) in &self.edits {
            if edit.is_delete() {
                files.remove(path);
            }
        }
        for (path, stored) in &self.placed {
            files.insert(Arc::clone(path), stored.clone());
        }
        Snapshot::from_stored(files)
    }
}

/// Results tied to the immutable candidate that was tested. The caller
/// cannot supply a different candidate or substitute a verdict at acceptance.
#[derive(Debug)]
pub struct CheckedCandidate<'a> {
    candidate: &'a Candidate,
    verdict: Verdict,
}

impl EvidenceId {
    /// Identify a recorded verdict for a specific candidate. This lets a
    /// reader check stored evidence for consistency. It neither authenticates
    /// the check runner nor creates a [`CheckedCandidate`] for acceptance.
    #[must_use]
    pub fn from_verdict(candidate: CandidateId, verdict: &Verdict) -> Self {
        let mut encoder = Encoder::new(context::EVIDENCE);
        encoder
            .bytes(tag::CANDIDATE, candidate.as_bytes())
            .count(tag::COUNT, verdict.outcomes.len());
        for outcome in &verdict.outcomes {
            encoder.str(tag::NAME, &outcome.check);
            match &outcome.result {
                Ok(()) => encoder.bytes(tag::PASS, &[]),
                Err(reason) => encoder.str(tag::FAIL, reason),
            };
        }
        Self::from_bytes(encoder.digest())
    }
}

impl CheckedCandidate<'_> {
    /// Inspect the outcomes without running the checks again.
    #[must_use]
    pub const fn verdict(&self) -> &Verdict {
        &self.verdict
    }

    /// The identity of the candidate that was checked.
    #[must_use]
    pub const fn candidate_id(&self) -> CandidateId {
        self.candidate.id
    }

    /// Identity of this local evidence: the candidate plus each check's name
    /// and outcome, in order. It records what the checks reported in this
    /// process; it does not prove which code ran or that anyone else
    /// verified it.
    #[must_use]
    pub fn evidence_id(&self) -> EvidenceId {
        EvidenceId::from_verdict(self.candidate.id, &self.verdict)
    }

    /// Produce the tested snapshot only if at least one check ran and all
    /// passed. Callers choose which checks to require.
    #[must_use]
    pub fn accept(self) -> Option<Snapshot> {
        (!self.verdict.outcomes.is_empty() && self.verdict.passed())
            .then(|| self.candidate.materialize())
    }
}

impl View for Candidate {
    fn read(&self, path: &str) -> Option<&[u8]> {
        overlay_read(&self.base, &self.edits, path)
    }

    fn paths(&self) -> Vec<&str> {
        overlay_paths(&self.base, &self.edits)
    }
}

/// Combines `changes`, all made against `base`, into a temporary candidate.
///
/// Changes are matched by file identity: identical edits converge, a rename
/// and a content edit of the same file combine, and any disagreement is
/// reported as a [`Conflict`]; no change silently overrides another. The
/// result depends only on the inputs: conflicts are sorted by path and sides
/// are sorted by change name.
///
/// # Errors
///
/// Returns [`ComposeError`] for an empty selection, a repeated change name, a
/// change made against another base, or conflicting edits.
pub fn compose(base: &Snapshot, changes: &[Change]) -> Result<Candidate, ComposeError> {
    merge::compose(base, changes, &[])
}

/// Like [`compose`], but applies explicit decisions to matching conflicts.
///
/// A decision applies only to the conflict it was made for: same base, same
/// contested file or path and the same participating revisions.
///
/// # Errors
///
/// Returns the errors of [`compose`] for conflicts without a decision.
/// Without remaining conflicts, returns [`ComposeError::StaleResolutions`]
/// when any decision matched nothing, [`ComposeError::DuplicateResolution`]
/// for two different decisions on one conflict and
/// [`ComposeError::InvalidResolution`] for a decision that names no side.
pub fn compose_with(
    base: &Snapshot,
    changes: &[Change],
    resolutions: &[Resolution],
) -> Result<Candidate, ComposeError> {
    merge::compose(base, changes, resolutions)
}

/// Like [`compose`], but combines different text edits of one file where
/// [`text::combine`] can merge them.
///
/// Only an ordinary edit-edit conflict is combined: a file from the base that
/// every participating change keeps, at its base path or at the one path a
/// rename moved it to, with different new contents. A rename and the edits
/// combine, so the merged file keeps its identity and lands at the renamed
/// path. When [`text::combine`] declines (overlapping edits, binary or
/// otherwise unmergeable content), the file reports the same
/// [`ConflictKind::EditEdit`] conflict as [`compose`]. Deletes, additions,
/// competing renames and path collisions are never combined; a combined
/// file still takes part in collision detection at its final path.
///
/// The candidate keeps the selected revisions and records no decisions;
/// combined content is not attributed to any revision. Each file's contents
/// are combined in content-identity order, so the result does not depend on
/// selection order or change names. When nothing needed combining, the
/// candidate and its identity are exactly those of [`compose`]. Otherwise
/// the identity uses its own derivation context and binds each combined
/// file's final path, file identity and merged content identity, so it never
/// equals a [`compose`] or [`compose_with`] identity.
///
/// # Scope
///
/// Persisted workflows replay candidates with [`compose_with`], which does
/// not combine text. A store therefore refuses to publish or restore a
/// combined candidate: replaying its revisions reports the edit-edit
/// conflict instead of reproducing the identity. To check a saved combined
/// candidate without depending on today's merge rules, use
/// [`replay_text`] with its saved merged contents. This function takes no
/// decisions. A decision for a conflict reported here applies only through
/// [`compose_with`], which does not combine text and may report the original
/// edit-edit conflict instead. Only files that several changes wrote are
/// compared, and normal [`compose`] calls skip this work entirely.
///
/// # Errors
///
/// Returns the errors of [`compose`] for conflicts that remain after
/// combining text.
pub fn compose_text(base: &Snapshot, changes: &[Change]) -> Result<Candidate, ComposeError> {
    merge::compose_text(base, changes)
}

/// Rebuilds a candidate that [`compose_text`] produced earlier, taking each
/// combined file's content from `merged` instead of running
/// [`text::combine`], so later changes to the merge rules cannot change or
/// reject a saved result.
///
/// `merged` is asked only for an ordinary edit-edit conflict that
/// [`compose_text`] would try to combine, with the file's final path, and
/// returns the saved merged bytes or `None` when nothing was saved for that
/// path. It never resolves other conflicts. With no such conflict it is
/// never called, and the result equals [`compose`].
///
/// Returns the candidate only when the rebuilt identity equals `expected`.
/// That identity binds the base tree, every selected revision (and through
/// it every input path and content) and, for each combined file, its final
/// path, file identity and merged content identity. Any difference in
/// inputs, merged bytes or the set of combined files yields `None`, as does
/// any conflict that remains.
#[must_use]
pub fn replay_text(
    base: &Snapshot,
    changes: &[Change],
    expected: CandidateId,
    mut merged: impl FnMut(&str) -> Option<Vec<u8>>,
) -> Option<Candidate> {
    merge::replay_text(base, changes, expected, &mut merged)
}

/// The function a [`Check`] runs.
pub type CheckFn = dyn Fn(&dyn View) -> Result<(), String> + Send + Sync;

/// A named, caller-defined rule evaluated against a [`View`].
pub struct Check {
    name: String,
    run: Box<CheckFn>,
}

impl Check {
    /// Creates a check. `run` returns `Err(reason)` to reject the view.
    pub fn new<F>(name: impl Into<String>, run: F) -> Self
    where
        F: Fn(&dyn View) -> Result<(), String> + Send + Sync + 'static,
    {
        Self {
            name: name.into(),
            run: Box::new(run),
        }
    }

    /// The check's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Runs the check against `view`.
    ///
    /// # Errors
    ///
    /// Returns the check's rejection reason.
    pub fn run(&self, view: &dyn View) -> Result<(), String> {
        (self.run)(view)
    }
}

impl fmt::Debug for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Check")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The result of one check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckOutcome {
    /// The check's name.
    pub check: String,
    /// `Ok` when it passed, otherwise the rejection reason.
    pub result: Result<(), String>,
}

/// Outcomes of [`verify`], in check order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    /// One outcome per check.
    pub outcomes: Vec<CheckOutcome>,
}

impl Verdict {
    /// Whether every check passed.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.outcomes.iter().all(|outcome| outcome.result.is_ok())
    }

    /// The outcomes that failed.
    pub fn failures(&self) -> impl Iterator<Item = &CheckOutcome> {
        self.outcomes
            .iter()
            .filter(|outcome| outcome.result.is_err())
    }
}

/// Runs every check against `view`. All checks run, even after a failure.
pub fn verify(view: &dyn View, checks: &[&Check]) -> Verdict {
    Verdict {
        outcomes: checks
            .iter()
            .map(|check| CheckOutcome {
                check: check.name.clone(),
                result: check.run(view),
            })
            .collect(),
    }
}

fn overlay_read<'a>(
    base: &'a Snapshot,
    edits: &'a BTreeMap<Arc<str>, Edit>,
    path: &str,
) -> Option<&'a [u8]> {
    match edits.get(path) {
        Some(Edit::Write(blob)) => Some(blob.as_ref()),
        Some(Edit::Delete) => None,
        None => base.read(path),
    }
}

fn overlay_paths<'a>(base: &'a Snapshot, edits: &'a BTreeMap<Arc<str>, Edit>) -> Vec<&'a str> {
    let mut paths: Vec<&str> = base
        .files
        .keys()
        .filter(|path| !matches!(edits.get(*path), Some(Edit::Delete)))
        .map(AsRef::as_ref)
        .collect();
    paths.extend(
        edits
            .iter()
            .filter(|(path, edit)| !edit.is_delete() && !base.has(path))
            .map(|(path, _)| path.as_ref()),
    );
    paths.sort_unstable();
    paths
}
