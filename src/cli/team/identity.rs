//! Compact identities of the CLI's session and review manifests.
//!
//! Core identities bind paths and bytes. These digests also bind everything
//! else the CLI records: executable bits, `--from` provenance and the session
//! a review belongs to. Each is a BLAKE3 digest of a tagged, length-prefixed
//! encoding under its own derivation context. A digest detects damage and
//! accidental edits; it does not authenticate who wrote a record.

use std::collections::BTreeMap;
use std::fmt;

use litze::BlobId;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{EditRecord, Edits, ReviewRecord, SessionRecord};

const SESSION: &str = "litze-cli 2026-12-21 session manifest v1";
const REVIEW: &str = "litze-cli 2026-12-21 review manifest v1";
const WORK: &str = "litze-cli 2026-12-21 agent work v1";

mod tag {
    pub const COUNT: u8 = 1;
    pub const TEXT: u8 = 2;
    pub const ID: u8 = 3;
    pub const WRITE: u8 = 4;
    pub const DELETE: u8 = 5;
    pub const MODE: u8 = 6;
}

/// A 256-bit digest, shown and stored as 64 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Digest([u8; 32]);

impl Digest {
    /// Placeholder while a record is built; never a valid identity of one.
    pub(super) const UNSET: Self = Self([0; 32]);

    /// The first 12 hex digits, for terminals.
    pub(super) fn short(self) -> String {
        let mut text = self.to_string();
        text.truncate(12);
        text
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in &self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({})", self.short())
    }
}

impl Serialize for Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Digest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse(&text).ok_or_else(|| serde::de::Error::custom("expected 64 lowercase hex digits"))
    }
}

fn parse(text: &str) -> Option<Digest> {
    let bytes = text.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut out = [0_u8; 32];
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let (&high, &low) = (pair.first()?, pair.get(1)?);
        *slot = (digit(high)? << 4) | digit(low)?;
    }
    Some(Digest(out))
}

struct Encoder(blake3::Hasher);

impl Encoder {
    fn new(context: &str) -> Self {
        Self(blake3::Hasher::new_derive_key(context))
    }

    fn bytes(&mut self, tag: u8, bytes: &[u8]) -> &mut Self {
        self.0.update(&[tag]);
        self.0.update(&(bytes.len() as u64).to_le_bytes());
        self.0.update(bytes);
        self
    }

    fn text(&mut self, text: &str) -> &mut Self {
        self.bytes(tag::TEXT, text.as_bytes())
    }

    fn id(&mut self, id: &[u8; 32]) -> &mut Self {
        self.bytes(tag::ID, id)
    }

    fn count(&mut self, count: usize) -> &mut Self {
        self.bytes(tag::COUNT, &(count as u64).to_le_bytes())
    }

    fn mode(&mut self, executable: bool) -> &mut Self {
        self.bytes(tag::MODE, &[u8::from(executable)])
    }

    fn edits(&mut self, edits: &BTreeMap<String, EditRecord>) -> &mut Self {
        self.count(edits.len());
        for (path, edit) in edits {
            self.text(path);
            match edit {
                EditRecord::Write { blob, executable } => self
                    .bytes(tag::WRITE, &[])
                    .id(blob.as_bytes())
                    .mode(*executable),
                EditRecord::Delete => self.bytes(tag::DELETE, &[]),
            };
        }
        self
    }

    fn finish(&self) -> Digest {
        Digest(*self.0.finalize().as_bytes())
    }
}

/// The identity of a session manifest: every field but `identity`.
pub(super) fn session(record: &SessionRecord) -> Digest {
    let mut enc = Encoder::new(SESSION);
    enc.bytes(tag::COUNT, &record.format.to_le_bytes())
        .text(&record.repo)
        .text(&record.commit)
        .id(record.base_tree.as_bytes())
        .count(record.agents.len());
    for agent in &record.agents {
        enc.text(agent);
    }
    enc.count(record.base.len());
    for (path, entry) in &record.base {
        enc.text(path)
            .id(entry.blob.as_bytes())
            .mode(entry.executable);
    }
    // Only a format that carries links adds them, so the identities of
    // sessions without links stay the same.
    if !record.links.is_empty() {
        enc.count(record.links.len());
        for (path, target) in &record.links {
            enc.text(path).text(target);
        }
    }
    enc.finish()
}

/// The identity of one agent's work: its name, core revision and every
/// edit with its mode. A revision alone omits modes.
pub(super) fn work(
    name: &str,
    revision: &litze::RevisionId,
    edits: &BTreeMap<String, EditRecord>,
) -> Digest {
    Encoder::new(WORK)
        .text(name)
        .id(revision.as_bytes())
        .edits(edits)
        .finish()
}

/// Edit records of in-memory edits, without storing any bytes.
pub(super) fn records(edits: &Edits) -> BTreeMap<String, EditRecord> {
    edits
        .iter()
        .map(|(path, edit)| {
            let record = match edit {
                Some(file) => EditRecord::Write {
                    blob: BlobId::of(&file.bytes),
                    executable: file.executable,
                },
                None => EditRecord::Delete,
            };
            (path.clone(), record)
        })
        .collect()
}

/// The identity of a review manifest: every field but `identity`, including
/// the session identity, agent work with modes and `--from` provenance.
pub(super) fn review(record: &ReviewRecord) -> Digest {
    let mut enc = Encoder::new(REVIEW);
    enc.bytes(tag::COUNT, &record.format.to_le_bytes())
        .id(&record.session.0)
        .text(&record.review)
        .text(&record.commit)
        .id(record.base_tree.as_bytes())
        .id(record.candidate.as_bytes())
        .count(record.agents.len());
    for agent in &record.agents {
        enc.id(&work(&agent.name, &agent.revision, &agent.edits).0);
    }
    enc.count(record.borrowed.len());
    for item in &record.borrowed {
        enc.text(&item.repo)
            .text(&item.commit)
            .text(&item.source)
            .text(&item.dest)
            .id(item.blob.as_bytes())
            .mode(item.executable);
    }
    enc.edits(&record.result).finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_round_trip_as_lowercase_hex() {
        let digest = Encoder::new(WORK).text("x").finish();
        assert_eq!(parse(&digest.to_string()), Some(digest));
        assert_eq!(digest.short().len(), 12);
        assert_eq!(parse(&digest.to_string().to_uppercase()), None);
        assert_eq!(parse("ab"), None);
    }

    #[test]
    fn work_binds_the_mode_of_a_new_file() {
        let revision = litze::RevisionId::from_bytes([7; 32]);
        let edit = |executable| {
            BTreeMap::from([(
                "tool".to_string(),
                EditRecord::Write {
                    blob: BlobId::of(b"#!"),
                    executable,
                },
            )])
        };
        let plain = work("a", &revision, &edit(false));
        assert_ne!(plain, work("a", &revision, &edit(true)));
        assert_ne!(plain, work("b", &revision, &edit(false)));
        assert_eq!(plain, work("a", &revision, &edit(false)));
    }
}
