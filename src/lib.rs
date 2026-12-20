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
//!   disagree about a path, it returns every [`Conflict`] in a deterministic
//!   order instead.
//! - [`verify`] runs caller-defined [`Check`]s against any [`View`], so a
//!   change can pass alone and the combined candidate can still be rejected.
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

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fmt;
use std::sync::Arc;

/// Immutable file content, shared between snapshots, workspaces and candidates.
pub type Blob = Arc<[u8]>;

/// Content-derived identity of a [`Snapshot`].
///
/// A compact display fingerprint. Composition also checks the actual base.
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

/// An immutable set of files. Cloning shares the underlying data.
#[derive(Clone, PartialEq, Eq)]
pub struct Snapshot {
    id: SnapshotId,
    files: Arc<BTreeMap<Arc<str>, Blob>>,
}

impl Snapshot {
    /// Builds a snapshot from `(path, content)` pairs. A later duplicate path
    /// replaces an earlier one.
    pub fn new<I, P, B>(files: I) -> Self
    where
        I: IntoIterator<Item = (P, B)>,
        P: AsRef<str>,
        B: AsRef<[u8]>,
    {
        let files: BTreeMap<Arc<str>, Blob> = files
            .into_iter()
            .map(|(path, content)| (Arc::from(path.as_ref()), Blob::from(content.as_ref())))
            .collect();
        Self::from_map(files)
    }

    fn from_map(files: BTreeMap<Arc<str>, Blob>) -> Self {
        let mut hash = Fnv::new();
        for (path, content) in &files {
            hash.field(path.as_bytes());
            hash.field(content);
        }
        Self {
            id: SnapshotId(hash.finish()),
            files: Arc::new(files),
        }
    }

    /// This snapshot's content-derived identity.
    #[must_use]
    pub const fn id(&self) -> SnapshotId {
        self.id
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
        }
    }

    /// Whether `other` shares this snapshot's storage instead of a copy.
    #[must_use]
    pub fn shares_storage_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.files, &other.files)
    }

    fn blob(&self, path: &str) -> Option<&Blob> {
        self.files.get(path)
    }
}

impl View for Snapshot {
    fn read(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(AsRef::as_ref)
    }

    fn paths(&self) -> Vec<&str> {
        self.files.keys().map(AsRef::as_ref).collect()
    }
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("id", &self.id)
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
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { path } => write!(f, "cannot delete {path}: it does not exist"),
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

    /// Writes `content` to `path`. Writing the base content back drops the edit.
    pub fn write(&mut self, path: impl AsRef<str>, content: impl AsRef<[u8]>) {
        let path = path.as_ref();
        let content = content.as_ref();
        if self.base.read(path) == Some(content) {
            self.edits.remove(path);
        } else {
            self.edits
                .insert(Arc::from(path), Edit::Write(Blob::from(content)));
        }
    }

    /// Deletes `path`.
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
        if self.base.blob(path).is_some() {
            self.edits.insert(Arc::from(path), Edit::Delete);
        } else {
            self.edits.remove(path);
        }
        Ok(())
    }

    /// Discards any private edit to `path`, restoring the base view.
    pub fn revert(&mut self, path: impl AsRef<str>) {
        self.edits.remove(path.as_ref());
    }

    /// The private edits, sorted by path.
    pub fn edits(&self) -> impl Iterator<Item = (&str, &Edit)> {
        self.edits.iter().map(|(path, edit)| (path.as_ref(), edit))
    }

    /// Freezes the current edits into an immutable change.
    #[must_use]
    pub fn change(&self) -> Change {
        Change {
            name: Arc::clone(&self.name),
            base: self.base.clone(),
            edits: Arc::new(self.edits.clone()),
        }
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

/// An immutable set of edits, named after its workspace, made against one base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    name: Arc<str>,
    base: Snapshot,
    edits: Arc<BTreeMap<Arc<str>, Edit>>,
}

impl Change {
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

    /// The edits, sorted by path.
    pub fn edits(&self) -> impl Iterator<Item = (&str, &Edit)> {
        self.edits.iter().map(|(path, edit)| (path.as_ref(), edit))
    }

    /// Whether the change edits nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }
}

/// How two or more changes disagree about one path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConflictKind {
    /// The path exists in the base and changes wrote different content.
    EditEdit,
    /// The path is missing from the base and changes created different content.
    AddAdd,
    /// At least one change deleted the path and another wrote it.
    DeleteEdit,
}

impl fmt::Display for ConflictKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::EditEdit => "edit/edit",
            Self::AddAdd => "add/add",
            Self::DeleteEdit => "delete/edit",
        })
    }
}

/// One path on which the selected changes disagree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// The contested path.
    pub path: String,
    /// The kind of disagreement.
    pub kind: ConflictKind,
    /// Every change touching the path with its edit, sorted by name.
    pub sides: Vec<(String, Edit)>,
}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.sides.iter().map(|(name, _)| name.as_str()).collect();
        write!(
            f,
            "{} conflict on {} between {}",
            self.kind,
            self.path,
            names.join(", ")
        )
    }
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
            } => write!(f, "change {change} is based on {found}, not {expected}"),
            Self::Conflicts(conflicts) => {
                write!(f, "{} conflict(s)", conflicts.len())?;
                for conflict in conflicts {
                    write!(f, "; {conflict}")?;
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
    base: Snapshot,
    changes: Vec<Arc<str>>,
    edits: BTreeMap<Arc<str>, Edit>,
}

impl Candidate {
    /// The shared base.
    #[must_use]
    pub const fn base(&self) -> &Snapshot {
        &self.base
    }

    /// Names of the composed changes, sorted by name.
    pub fn changes(&self) -> impl Iterator<Item = &str> {
        self.changes.iter().map(AsRef::as_ref)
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
            match edit {
                Edit::Write(blob) => {
                    files.insert(Arc::clone(path), Arc::clone(blob));
                }
                Edit::Delete => {
                    files.remove(path);
                }
            }
        }
        Snapshot::from_map(files)
    }
}

/// Results tied to the immutable candidate that was tested. The caller
/// cannot supply a different candidate or substitute a verdict at acceptance.
#[derive(Debug)]
pub struct CheckedCandidate<'a> {
    candidate: &'a Candidate,
    verdict: Verdict,
}

impl CheckedCandidate<'_> {
    /// Inspect the outcomes without running the checks again.
    #[must_use]
    pub const fn verdict(&self) -> &Verdict {
        &self.verdict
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
/// Identical edits from several changes converge. Any disagreement on a path
/// is reported as a [`Conflict`]; no change silently overrides another. The
/// result depends only on the inputs: conflicts are sorted by path and sides
/// are sorted by change name.
///
/// # Errors
///
/// Returns [`ComposeError`] for an empty selection, a repeated change name, a
/// change made against another base, or conflicting edits.
pub fn compose(base: &Snapshot, changes: &[Change]) -> Result<Candidate, ComposeError> {
    if changes.is_empty() {
        return Err(ComposeError::Empty);
    }
    let mut ordered: Vec<_> = changes.iter().collect();
    ordered.sort_unstable_by_key(|c| &c.name);
    let mut names: Vec<Arc<str>> = Vec::with_capacity(changes.len());
    for &change in &ordered {
        if !base.shares_storage_with(&change.base) && &change.base != base {
            return Err(ComposeError::BaseMismatch {
                change: change.name.to_string(),
                expected: base.id,
                found: change.base.id,
            });
        }
        if names.last() == Some(&change.name) {
            return Err(ComposeError::DuplicateChange {
                name: change.name.to_string(),
            });
        }
        names.push(Arc::clone(&change.name));
    }

    let mut touched: BTreeMap<Arc<str>, Vec<(&Change, &Edit)>> = BTreeMap::new();
    for change in ordered {
        for (path, edit) in change.edits.iter() {
            touched
                .entry(Arc::clone(path))
                .or_default()
                .push((change, edit));
        }
    }

    let mut edits = BTreeMap::new();
    let mut conflicts = Vec::new();
    for (path, sides) in touched {
        let Some(((_, first), rest)) = sides.split_first() else {
            continue;
        };
        if rest.iter().all(|(_, edit)| edit == first) {
            if let Entry::Vacant(slot) = edits.entry(path) {
                slot.insert((*first).clone());
            }
            continue;
        }
        let kind = if sides.iter().any(|(_, edit)| edit.is_delete()) {
            ConflictKind::DeleteEdit
        } else if base.blob(&path).is_some() {
            ConflictKind::EditEdit
        } else {
            ConflictKind::AddAdd
        };
        conflicts.push(Conflict {
            path: path.to_string(),
            kind,
            sides: sides
                .iter()
                .map(|(change, edit)| (change.name.to_string(), (*edit).clone()))
                .collect(),
        });
    }

    if conflicts.is_empty() {
        Ok(Candidate {
            base: base.clone(),
            changes: names,
            edits,
        })
    } else {
        Err(ComposeError::Conflicts(conflicts))
    }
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
            .filter(|(path, edit)| !edit.is_delete() && base.blob(path).is_none())
            .map(|(path, _)| path.as_ref()),
    );
    paths.sort_unstable();
    paths
}

/// 64-bit FNV-1a with length-prefixed fields, so that the id is stable across
/// platforms and runs.
struct Fnv(u64);

impl Fnv {
    const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn bytes(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn field(&mut self, bytes: &[u8]) {
        self.bytes(&(bytes.len() as u64).to_le_bytes());
        self.bytes(bytes);
    }

    const fn finish(&self) -> u64 {
        self.0
    }
}
