//! Stable, strongly typed identities.
//!
//! Every identity is a 256-bit BLAKE3 digest of a versioned, unambiguous
//! encoding: each kind of identity uses its own derivation context, and every
//! field is tagged and length-prefixed. Identities are therefore independent
//! of process and platform. Changing an encoding requires a new context
//! version. A digest identifies data without authenticating its author.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Error when parsing an identity from its hexadecimal form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseIdError {
    /// The kind of identity that was expected.
    pub kind: &'static str,
}

impl fmt::Display for ParseIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "expected a {} as 64 lowercase hex digits", self.kind)
    }
}

impl std::error::Error for ParseIdError {}

fn parse_hex(text: &str, kind: &'static str) -> Result<[u8; 32], ParseIdError> {
    let error = ParseIdError { kind };
    let bytes = text.as_bytes();
    if bytes.len() != 64 {
        return Err(error);
    }
    let mut out = [0_u8; 32];
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        };
        let (Some(&high), Some(&low)) = (pair.first(), pair.get(1)) else {
            return Err(error);
        };
        let (Some(high), Some(low)) = (digit(high), digit(low)) else {
            return Err(error);
        };
        *slot = (high << 4) | low;
    }
    Ok(out)
}

macro_rules! identity {
    ($(#[$meta:meta])* $name:ident, $kind:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name([u8; 32]);

        impl $name {
            /// The raw 32-byte digest.
            #[must_use]
            pub const fn as_bytes(&self) -> &[u8; 32] {
                &self.0
            }

            /// Wraps a raw digest. Records validate derived identities on
            /// import; a raw value proves nothing by itself.
            #[must_use]
            pub const fn from_bytes(bytes: [u8; 32]) -> Self {
                Self(bytes)
            }

            /// The first 12 hex digits, for logs and terminals.
            #[must_use]
            pub fn short(&self) -> String {
                let mut text = self.to_string();
                text.truncate(12);
                text
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                for byte in &self.0 {
                    write!(f, "{byte:02x}")?;
                }
                Ok(())
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.short())
            }
        }

        impl FromStr for $name {
            type Err = ParseIdError;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                parse_hex(text, $kind).map(Self)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = String::deserialize(deserializer)?;
                text.parse().map_err(serde::de::Error::custom)
            }
        }
    };
}

identity!(
    /// Identity of file content: the digest of its bytes.
    BlobId,
    "blob id"
);
identity!(
    /// Identity of a file that survives renames and content edits.
    ///
    /// Files in [`Snapshot::new`](crate::Snapshot::new) derive it from their
    /// path. A file created in a workspace derives it from the base tree and
    /// its path, so a copy is always a new file.
    FileId,
    "file id"
);
identity!(
    /// Identity of a whole snapshot: every path with its file and blob
    /// identity. Two snapshots with equal bytes but different file
    /// histories have different tree identities.
    TreeId,
    "tree id"
);
identity!(
    /// Identity of a change goal: the base tree plus the workspace name. It
    /// stays the same while the workspace keeps changing.
    ChangeId,
    "change id"
);
identity!(
    /// Identity of one immutable revision of a change: its goal plus every
    /// identity-level edit. Equal files reached by different edits differ.
    RevisionId,
    "revision id"
);
identity!(
    /// Identity of a composed candidate: base tree, selected revisions and
    /// the conflict decisions that were applied. Independent of input order.
    ///
    /// A [`compose_text`](crate::compose_text) candidate that combined text
    /// uses its own derivation context and also binds the path, file and
    /// content identity of every combined file.
    CandidateId,
    "candidate id"
);
identity!(
    /// Identity of one conflict: base tree, kind, contested file or path and
    /// every participating revision.
    ConflictId,
    "conflict id"
);
identity!(
    /// Identity of a reusable conflict decision: the conflict plus the
    /// chosen side.
    DecisionId,
    "decision id"
);
identity!(
    /// Identity of local check evidence: a candidate plus the names and
    /// outcomes of the checks that ran against it, in order.
    ///
    /// It records what a caller's checks reported in this process. It is
    /// not a signature and does not prove which code ran or where.
    EvidenceId,
    "evidence id"
);

/// Derivation contexts. Bump the version suffix whenever an encoding changes.
pub(crate) mod context {
    pub const BLOB: &str = "litze 2026-12-20 blob v1";
    pub const ROOT_FILE: &str = "litze 2026-12-20 root file v1";
    pub const NEW_FILE: &str = "litze 2026-12-20 new file v1";
    pub const TREE: &str = "litze 2026-12-20 tree v1";
    pub const CONTENT: &str = "litze 2026-12-20 content fingerprint v1";
    pub const CHANGE: &str = "litze 2026-12-20 change v1";
    pub const REVISION: &str = "litze 2026-12-20 revision v1";
    pub const CANDIDATE: &str = "litze 2026-12-20 candidate v1";
    pub const TEXT_CANDIDATE: &str = "litze 2026-12-21 text candidate v1";
    pub const CONFLICT: &str = "litze 2026-12-20 conflict v1";
    pub const DECISION: &str = "litze 2026-12-20 decision v1";
    pub const EVIDENCE: &str = "litze 2026-12-20 evidence v1";
}

/// Canonical field encoder: one tag byte per field, then the length as a
/// little-endian `u64`, then the bytes.
pub(crate) struct Encoder(blake3::Hasher);

impl Encoder {
    pub fn new(context: &str) -> Self {
        Self(blake3::Hasher::new_derive_key(context))
    }

    pub fn bytes(&mut self, tag: u8, bytes: &[u8]) -> &mut Self {
        self.0.update(&[tag]);
        self.0.update(&(bytes.len() as u64).to_le_bytes());
        self.0.update(bytes);
        self
    }

    pub fn str(&mut self, tag: u8, text: &str) -> &mut Self {
        self.bytes(tag, text.as_bytes())
    }

    pub fn count(&mut self, tag: u8, count: usize) -> &mut Self {
        self.bytes(tag, &(count as u64).to_le_bytes())
    }

    pub fn digest(&self) -> [u8; 32] {
        *self.0.finalize().as_bytes()
    }
}

/// Field tags shared by the encoders.
pub(crate) mod tag {
    pub const PATH: u8 = 1;
    pub const FILE: u8 = 2;
    pub const BLOB: u8 = 3;
    pub const TREE: u8 = 4;
    pub const NAME: u8 = 5;
    pub const CHANGE: u8 = 6;
    pub const COUNT: u8 = 7;
    pub const FROM: u8 = 8;
    pub const TO: u8 = 9;
    pub const DELETED: u8 = 10;
    pub const UNCHANGED: u8 = 11;
    pub const REVISION: u8 = 12;
    pub const DECISION: u8 = 13;
    pub const KIND: u8 = 14;
    pub const CONFLICT: u8 = 15;
    pub const CANDIDATE: u8 = 16;
    pub const PASS: u8 = 17;
    pub const FAIL: u8 = 18;
    pub const NONE: u8 = 19;
}

impl TreeId {
    /// Computes the tree identity from metadata alone, without reading blobs.
    ///
    /// Supply exactly one entry per file in ascending path order, as in a
    /// snapshot. This encodes the supplied order and does no path validation.
    #[must_use]
    pub fn from_entries<'a>(
        entries: impl ExactSizeIterator<Item = (&'a str, FileId, BlobId)>,
    ) -> Self {
        let mut tree = Encoder::new(context::TREE);
        tree.count(tag::COUNT, entries.len());
        for (path, file, blob) in entries {
            tree.str(tag::PATH, path)
                .bytes(tag::FILE, file.as_bytes())
                .bytes(tag::BLOB, blob.as_bytes());
        }
        Self::from_bytes(tree.digest())
    }
}

impl BlobId {
    /// The identity of `content`.
    #[must_use]
    pub fn of(content: &[u8]) -> Self {
        Self(
            blake3::Hasher::new_derive_key(context::BLOB)
                .update(content)
                .finalize()
                .into(),
        )
    }
}

impl FileId {
    pub(crate) fn root(path: &str) -> Self {
        Self(
            Encoder::new(context::ROOT_FILE)
                .str(tag::PATH, path)
                .digest(),
        )
    }

    pub(crate) fn created(base: TreeId, path: &str) -> Self {
        Self(
            Encoder::new(context::NEW_FILE)
                .bytes(tag::TREE, base.as_bytes())
                .str(tag::PATH, path)
                .digest(),
        )
    }
}
