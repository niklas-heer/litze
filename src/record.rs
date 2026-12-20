//! Portable records for snapshots, revisions and decisions.
//!
//! Records are plain data with `serde` support, so callers can store or send
//! them in any format. The library itself performs no I/O. Importing a record
//! recomputes every derived identity and rejects anything that does not
//! match, including non-canonical edits. A valid record is internally
//! consistent; it is not signed and says nothing about who produced it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{
    Blob, BlobId, Change, ChangeId, DecisionId, Edit, FileId, Resolution, RevisionId, Snapshot,
    Stored, TreeId,
};

/// The record format written by this version of Litze.
pub const FORMAT: u32 = 1;

/// File content in a record: UTF-8 text when possible, otherwise hex.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    /// Valid UTF-8 content.
    Text(String),
    /// Any other bytes as lowercase hex digits.
    Hex(String),
}

impl Content {
    /// Encodes `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        if let Ok(text) = std::str::from_utf8(bytes) {
            return Self::Text(text.to_string());
        }
        let mut hex = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(hex, "{byte:02x}");
        }
        Self::Hex(hex)
    }

    /// Decodes the bytes, or `None` for malformed hex.
    #[must_use]
    pub fn decode(&self) -> Option<Vec<u8>> {
        match self {
            Self::Text(text) => Some(text.as_bytes().to_vec()),
            Self::Hex(hex) => {
                if hex.len() % 2 != 0 {
                    return None;
                }
                hex.as_bytes()
                    .chunks_exact(2)
                    .map(|pair| {
                        std::str::from_utf8(pair)
                            .ok()
                            .filter(|digits| {
                                digits
                                    .bytes()
                                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                            })
                            .and_then(|digits| u8::from_str_radix(digits, 16).ok())
                    })
                    .collect()
            }
        }
    }
}

/// One file of a [`SnapshotRecord`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileRecord {
    /// The path.
    pub path: String,
    /// The file identity, which may come from an earlier rename.
    pub file: FileId,
    /// The content identity.
    pub blob: BlobId,
    /// The content.
    pub content: Content,
}

/// A complete snapshot, sorted by path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotRecord {
    /// Record format, currently [`FORMAT`].
    pub format: u32,
    /// The tree identity recomputed on import.
    pub tree: TreeId,
    /// Every file.
    pub files: Vec<FileRecord>,
}

/// What one revision does to one file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpRecord {
    /// The file identity.
    pub file: FileId,
    /// Base path, or `None` for a created file.
    pub from: Option<String>,
    /// Final path, or `None` when the file is deleted.
    pub to: Option<String>,
    /// New content identity, or `None` when the content is unchanged.
    pub blob: Option<BlobId>,
    /// New content, present exactly when `blob` is.
    pub content: Option<Content>,
}

/// One immutable revision of a change, relative to its base.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevisionRecord {
    /// Record format, currently [`FORMAT`].
    pub format: u32,
    /// The workspace name.
    pub name: String,
    /// The base tree.
    pub base: TreeId,
    /// The change goal, derived from base and name.
    pub change: ChangeId,
    /// The revision, derived from the goal and the operations.
    pub revision: RevisionId,
    /// File-level operations, sorted by file identity.
    pub ops: Vec<OpRecord>,
}

/// A reusable conflict decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolutionRecord {
    /// Record format, currently [`FORMAT`].
    pub format: u32,
    /// The decision, derived from conflict, chosen revision and occupant.
    pub decision: DecisionId,
    /// The conflict.
    pub conflict: crate::ConflictId,
    /// The base tree.
    pub base: TreeId,
    /// The chosen side's revision.
    pub chosen: RevisionId,
    /// For a collision, the file that takes the path.
    pub occupant: Option<FileId>,
    /// The chosen side's name, for display.
    pub side: String,
    /// Every participating revision, sorted.
    pub participants: Vec<RevisionId>,
}

/// Why a record was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordError {
    /// The record uses another format.
    UnsupportedFormat {
        /// The format found.
        found: u32,
    },
    /// Content is not valid hex.
    InvalidContent {
        /// The path concerned.
        path: String,
    },
    /// Content does not match its blob identity.
    BlobMismatch {
        /// The path concerned.
        path: String,
    },
    /// A path appears twice.
    DuplicatePath {
        /// The path.
        path: String,
    },
    /// A file identity appears twice.
    DuplicateFile {
        /// The file.
        file: FileId,
    },
    /// The recomputed tree differs from the recorded one.
    TreeMismatch {
        /// Recorded.
        recorded: TreeId,
        /// Recomputed.
        computed: TreeId,
    },
    /// A revision was recorded against another base.
    BaseMismatch {
        /// The base supplied on import.
        expected: TreeId,
        /// The base in the record.
        found: TreeId,
    },
    /// The recorded change goal is not derived from base and name.
    ChangeMismatch {
        /// Recorded.
        recorded: ChangeId,
        /// Recomputed.
        computed: ChangeId,
    },
    /// An operation is inconsistent with the base.
    InvalidOp {
        /// The file concerned.
        file: FileId,
        /// What is wrong.
        reason: &'static str,
    },
    /// The operations are valid but not in the canonical form a workspace
    /// produces, so their identity would be ambiguous.
    NotCanonical,
    /// The recomputed revision differs from the recorded one.
    RevisionMismatch {
        /// Recorded.
        recorded: RevisionId,
        /// Recomputed.
        computed: RevisionId,
    },
    /// A decision record is inconsistent.
    InvalidDecision {
        /// What is wrong.
        reason: &'static str,
    },
}

impl fmt::Display for RecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFormat { found } => write!(f, "unsupported record format {found}"),
            Self::InvalidContent { path } => write!(f, "{path}: content is not valid hex"),
            Self::BlobMismatch { path } => write!(f, "{path}: content does not match its blob id"),
            Self::DuplicatePath { path } => write!(f, "{path} appears twice"),
            Self::DuplicateFile { file } => write!(f, "file {} appears twice", file.short()),
            Self::TreeMismatch { recorded, computed } => write!(
                f,
                "tree {} does not match its files ({})",
                recorded.short(),
                computed.short()
            ),
            Self::BaseMismatch { expected, found } => write!(
                f,
                "revision is based on {}, not {}",
                found.short(),
                expected.short()
            ),
            Self::ChangeMismatch { recorded, computed } => write!(
                f,
                "change {} does not match base and name ({})",
                recorded.short(),
                computed.short()
            ),
            Self::InvalidOp { file, reason } => write!(f, "file {}: {reason}", file.short()),
            Self::NotCanonical => f.write_str("operations are not in canonical form"),
            Self::RevisionMismatch { recorded, computed } => write!(
                f,
                "revision {} does not match its operations ({})",
                recorded.short(),
                computed.short()
            ),
            Self::InvalidDecision { reason } => write!(f, "invalid decision: {reason}"),
        }
    }
}

impl std::error::Error for RecordError {}

const fn check_format(format: u32) -> Result<(), RecordError> {
    if format == FORMAT {
        Ok(())
    } else {
        Err(RecordError::UnsupportedFormat { found: format })
    }
}

fn decode(content: &Content, blob: BlobId, path: &str) -> Result<Blob, RecordError> {
    let bytes = content
        .decode()
        .ok_or_else(|| RecordError::InvalidContent {
            path: path.to_string(),
        })?;
    if BlobId::of(&bytes) != blob {
        return Err(RecordError::BlobMismatch {
            path: path.to_string(),
        });
    }
    Ok(Blob::from(bytes))
}

impl Snapshot {
    /// Exports every file with its identities.
    #[must_use]
    pub fn to_record(&self) -> SnapshotRecord {
        SnapshotRecord {
            format: FORMAT,
            tree: self.tree,
            files: self
                .files
                .iter()
                .map(|(path, stored)| FileRecord {
                    path: path.to_string(),
                    file: stored.file,
                    blob: stored.blob_id,
                    content: Content::of(&stored.blob),
                })
                .collect(),
        }
    }

    /// Rebuilds a snapshot, keeping recorded file identities.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError`] when content, blob identities, paths, file
    /// identities or the tree identity are inconsistent.
    pub fn from_record(record: &SnapshotRecord) -> Result<Self, RecordError> {
        check_format(record.format)?;
        let mut files = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for entry in &record.files {
            let blob = decode(&entry.content, entry.blob, &entry.path)?;
            if !seen.insert(entry.file) {
                return Err(RecordError::DuplicateFile { file: entry.file });
            }
            let stored = Stored {
                file: entry.file,
                blob_id: entry.blob,
                blob,
            };
            if files
                .insert(Arc::from(entry.path.as_str()), stored)
                .is_some()
            {
                return Err(RecordError::DuplicatePath {
                    path: entry.path.clone(),
                });
            }
        }
        let snapshot = Self::from_stored(files);
        if snapshot.tree != record.tree {
            return Err(RecordError::TreeMismatch {
                recorded: record.tree,
                computed: snapshot.tree,
            });
        }
        Ok(snapshot)
    }
}

impl Change {
    /// Exports this revision, including renames, relative to its base.
    #[must_use]
    pub fn to_record(&self) -> RevisionRecord {
        RevisionRecord {
            format: FORMAT,
            name: self.name.to_string(),
            base: self.base.tree,
            change: self.goal,
            revision: self.revision,
            ops: self
                .ops
                .iter()
                .map(|op| OpRecord {
                    file: op.file,
                    from: op.from.as_deref().map(str::to_string),
                    to: op.to.as_deref().map(str::to_string),
                    blob: op.content.as_ref().map(|(_, id)| *id),
                    content: op.content.as_ref().map(|(blob, _)| Content::of(blob)),
                })
                .collect(),
        }
    }

    /// Replays a revision on `base`, recomputing and checking every derived
    /// identity. The result equals the exported change.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError`] when the record belongs to another base, an
    /// operation does not fit the base, the operations are not canonical or
    /// any identity does not match.
    pub fn from_record(base: &Snapshot, record: &RevisionRecord) -> Result<Self, RecordError> {
        check_format(record.format)?;
        if record.base != base.tree {
            return Err(RecordError::BaseMismatch {
                expected: base.tree,
                found: record.base,
            });
        }
        let computed = ChangeId::derive(base.tree, &record.name);
        if computed != record.change {
            return Err(RecordError::ChangeMismatch {
                recorded: record.change,
                computed,
            });
        }

        let blobs = validate_ops(base, record)?;

        let mut workspace = base.fork(record.name.clone());
        for op in &record.ops {
            let Some(from) = op.from.as_deref() else {
                continue;
            };
            if op.to.as_deref() == Some(from) {
                continue;
            }
            let from: Arc<str> = Arc::from(from);
            workspace.edits.insert(Arc::clone(&from), Edit::Delete);
            if let Some(to) = op.to.as_deref() {
                let to: Arc<str> = Arc::from(to);
                workspace.moves.insert(Arc::clone(&from), Arc::clone(&to));
                workspace.moved_in.insert(to, from);
            }
        }
        let mut targets = BTreeSet::new();
        for (op, blob) in record.ops.iter().zip(blobs) {
            let Some(to) = op.to.as_deref() else {
                continue;
            };
            if !targets.insert(to) {
                return Err(RecordError::InvalidOp {
                    file: op.file,
                    reason: "two files share a path",
                });
            }
            let blob = blob
                .or_else(|| {
                    op.from
                        .as_deref()
                        .and_then(|from| base.stored(from))
                        .map(|stored| Arc::clone(&stored.blob))
                })
                .ok_or(RecordError::InvalidOp {
                    file: op.file,
                    reason: "file has no content",
                })?;
            workspace.edits.insert(Arc::from(to), Edit::Write(blob));
        }

        let change = workspace.change();
        if change.to_record().ops != record.ops {
            return Err(RecordError::NotCanonical);
        }
        if change.revision != record.revision {
            return Err(RecordError::RevisionMismatch {
                recorded: record.revision,
                computed: change.revision,
            });
        }
        Ok(change)
    }
}

impl Resolution {
    /// Exports this decision.
    #[must_use]
    pub fn to_record(&self) -> ResolutionRecord {
        ResolutionRecord {
            format: FORMAT,
            decision: self.decision,
            conflict: self.conflict,
            base: self.base,
            chosen: self.chosen,
            occupant: self.occupant,
            side: self.side.clone(),
            participants: self.participants.clone(),
        }
    }

    /// Rebuilds a decision, checking its derived identity.
    ///
    /// # Errors
    ///
    /// Returns [`RecordError`] when the decision identity does not match or
    /// the chosen revision is not a sorted, unique participant.
    pub fn from_record(record: &ResolutionRecord) -> Result<Self, RecordError> {
        check_format(record.format)?;
        if !record.participants.windows(2).all(|pair| match pair {
            [a, b] => a < b,
            _ => true,
        }) {
            return Err(RecordError::InvalidDecision {
                reason: "participants must be sorted and unique",
            });
        }
        if !record.participants.contains(&record.chosen) {
            return Err(RecordError::InvalidDecision {
                reason: "the chosen revision does not participate",
            });
        }
        let resolution = Self::new(
            record.conflict,
            record.base,
            record.chosen,
            record.occupant,
            record.side.clone(),
            record.participants.clone(),
        );
        if resolution.decision != record.decision {
            return Err(RecordError::InvalidDecision {
                reason: "decision identity does not match its fields",
            });
        }
        Ok(resolution)
    }
}

/// Checks each operation against the base and decodes its content.
fn validate_ops(
    base: &Snapshot,
    record: &RevisionRecord,
) -> Result<Vec<Option<Blob>>, RecordError> {
    let mut seen = BTreeSet::new();
    let mut blobs = Vec::with_capacity(record.ops.len());
    for op in &record.ops {
        let invalid = |reason| RecordError::InvalidOp {
            file: op.file,
            reason,
        };
        if !seen.insert(op.file) {
            return Err(RecordError::DuplicateFile { file: op.file });
        }
        let path = op.to.as_deref().or(op.from.as_deref()).unwrap_or_default();
        let blob = match (&op.blob, &op.content) {
            (Some(id), Some(content)) => Some(decode(content, *id, path)?),
            (None, None) => None,
            _ => return Err(invalid("blob and content must appear together")),
        };
        match (&op.from, &op.to) {
            (Some(from), _) => {
                let stored = base
                    .stored(from)
                    .ok_or_else(|| invalid("base path does not exist"))?;
                if stored.file != op.file {
                    return Err(invalid("file identity does not match the base path"));
                }
            }
            (None, Some(to)) => {
                if FileId::created(base.tree, to) != op.file {
                    return Err(invalid("created file identity does not match its path"));
                }
                if blob.is_none() {
                    return Err(invalid("created file has no content"));
                }
            }
            (None, None) => return Err(invalid("operation has no path")),
        }
        if op.to.is_none() && blob.is_some() {
            return Err(invalid("deleted file carries content"));
        }
        blobs.push(blob);
    }
    Ok(blobs)
}
