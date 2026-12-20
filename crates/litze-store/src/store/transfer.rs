//! Record-level replication between trusted stores.
//!
//! A peer lists its validated records with [`Store::inventory`], sends each
//! missing one as the exact canonical bytes from [`Store::export_record`],
//! and the receiver installs it with [`Store::import_record`]. Import runs
//! the same validation as a local read and the same write path as a local
//! put or publication. Nothing is installed until the record, its name and
//! every dependency it names have been checked, so a rejected record leaves
//! the store unchanged.
//!
//! Replication grants no authority of its own. A release arrives with the
//! evidence its publisher recorded; the receiver recomposes the candidate
//! and its tree from stored inputs and recomputes that evidence from the
//! recorded passing checks, exactly as [`Store::release`] does. It never runs
//! checks or records new check claims.

use litze::{
    CandidateId, Change, DecisionId, EvidenceId, Resolution, ResolutionRecord, RevisionId,
    RevisionRecord, Snapshot, SnapshotRecord, TreeId,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{
    Backend, Error, Loader, ReleaseRecord, Store, decision_key, encode, release_key, revision_key,
    tree_key,
};
use crate::backend::{Dependencies, Write, persist};

/// The name of one immutable record, as exchanged between peers.
///
/// The derived order lists every snapshot, then every revision, decision
/// and release. Each kind depends only on kinds before it, so installing a
/// sorted list of keys installs dependencies first.
///
/// A release slot is identified by its candidate. Two keys with the same
/// candidate and different evidence name competing releases, and a store
/// holds at most one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum RecordKey {
    /// A snapshot.
    Tree(TreeId),
    /// A revision on a stored snapshot.
    Revision(RevisionId),
    /// A decision between stored revisions.
    Decision(DecisionId),
    /// A release of a checked candidate.
    Release {
        /// The released candidate, which identifies the release slot.
        candidate: CandidateId,
        /// The evidence the release records.
        evidence: EvidenceId,
    },
}

impl RecordKey {
    /// The record's name in the backend.
    fn name(self) -> String {
        match self {
            Self::Tree(id) => tree_key(id),
            Self::Revision(id) => revision_key(id),
            Self::Decision(id) => decision_key(id),
            Self::Release { candidate, .. } => release_key(candidate),
        }
    }
}

/// Decodes incoming bytes as the record kind its key names.
fn decode<T: DeserializeOwned>(name: &str, bytes: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(bytes).map_err(|err| Error::Malformed {
        key: name.to_string(),
        reason: err.to_string(),
    })
}

/// Only the canonical encoding can satisfy an exact retry later, so any
/// other spelling of a valid record is refused before it is installed.
fn require_canonical(name: &str, bytes: &[u8], canonical: &[u8]) -> Result<(), Error> {
    if bytes == canonical {
        Ok(())
    } else {
        Err(Error::Malformed {
            key: name.to_string(),
            reason: "not the canonical encoding".to_string(),
        })
    }
}

impl<B: Backend> Store<B> {
    /// Validates every record and lists its key, sorted and unique, so
    /// dependencies come first. Refuses noncanonical encodings even if a
    /// peer already holds the same key.
    ///
    /// Names reported here are made durable first: a listed record may have
    /// been installed by a writer that failed before its directory sync.
    /// Stop writers for the duration, as for [`Self::rebuild`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnexpectedKey`] or the first validation error, as
    /// [`Self::rebuild`] does, and [`Error::Io`] when the barrier fails.
    pub fn inventory(&mut self) -> Result<Vec<RecordKey>, Error> {
        let (index, evidence) = self.validate_all(true)?;
        self.backend.sync_dir()?;
        let mut keys = Vec::with_capacity(
            index.snapshots.len()
                + index.revisions.len()
                + index.decisions.len()
                + index.releases.len(),
        );
        keys.extend(index.snapshots.into_iter().map(RecordKey::Tree));
        keys.extend(index.revisions.into_iter().map(RecordKey::Revision));
        keys.extend(index.decisions.into_iter().map(RecordKey::Decision));
        keys.extend(
            index
                .releases
                .into_iter()
                .zip(evidence)
                .map(|(candidate, evidence)| RecordKey::Release {
                    candidate,
                    evidence,
                }),
        );
        Ok(keys)
    }

    /// Returns the stored canonical bytes of one record after validating it
    /// and every record it depends on.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Missing`] or a validation error for the record or a
    /// dependency, [`Error::Inconsistent`] when the stored bytes are valid
    /// but not canonical, and [`Error::ReleaseConflict`] when the stored
    /// release holds other evidence than `key` names.
    pub fn export_record(&self, key: RecordKey) -> Result<Vec<u8>, Error> {
        let name = key.name();
        let mut loader = Loader::new(&self.backend);
        let canonical = match key {
            RecordKey::Tree(id) => encode(&loader.snapshot(id)?.to_record())?,
            RecordKey::Revision(id) => encode(&loader.revision(id)?.to_record())?,
            RecordKey::Decision(id) => encode(&loader.decision(id)?.to_record())?,
            RecordKey::Release {
                candidate,
                evidence,
            } => {
                let (release, _) = loader.release(candidate)?;
                if release.evidence != evidence {
                    return Err(Error::ReleaseConflict { candidate });
                }
                encode(&ReleaseRecord::of(&release))?
            }
        };
        let stored = self
            .backend
            .read(&name)?
            .ok_or_else(|| Error::Missing { key: name.clone() })?;
        if stored != canonical {
            return Err(Self::noncanonical(name));
        }
        Ok(stored)
    }

    /// Validates one record received from a trusted peer and installs it
    /// durably, or confirms durably that the identical record is present.
    ///
    /// The bytes must decode as the kind `key` names, carry exactly that
    /// identity, be the canonical encoding and pass the same validation as
    /// a local read, with every dependency already stored. A release must
    /// recompose to its candidate and tree from stored inputs and its
    /// evidence must match its recorded checks. Retrying after an ambiguous
    /// failure is safe.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Malformed`] for undecodable or non-canonical bytes,
    /// [`Error::WrongId`] when the content names another identity than
    /// `key`, [`Error::Missing`] for an absent dependency, the validation
    /// errors of [`Self::put_revision`], [`Self::put_decision`] and
    /// [`Self::release`], [`Error::ReleaseConflict`] when the candidate is
    /// already released with other evidence, and [`Error::Io`] when a write
    /// or barrier fails. Nothing is installed unless the call succeeds or
    /// fails with [`Error::Io`].
    pub fn import_record(&mut self, key: RecordKey, bytes: &[u8]) -> Result<(), Error> {
        let name = key.name();
        match key {
            RecordKey::Tree(id) => {
                let record: SnapshotRecord = decode(&name, bytes)?;
                let snapshot = Snapshot::from_record(&record).map_err(|source| Error::Record {
                    key: name.clone(),
                    source,
                })?;
                if snapshot.tree_id() != id {
                    return Err(Error::WrongId { key: name });
                }
                require_canonical(&name, bytes, &encode(&snapshot.to_record())?)?;
                // `bytes` are now the canonical encoding of a validated
                // snapshot. Persist them as they are instead of encoding the
                // whole tree again in `put_snapshot`.
                if persist(&mut self.backend, &name, bytes, Dependencies::None)? == Write::Different
                {
                    self.snapshot(id)?;
                    return Err(Self::noncanonical(name));
                }
            }
            RecordKey::Revision(id) => {
                let record: RevisionRecord = decode(&name, bytes)?;
                if record.revision != id {
                    return Err(Error::WrongId { key: name });
                }
                let base = Loader::new(&self.backend).snapshot(record.base)?;
                let change =
                    Change::from_record(&base, &record).map_err(|source| Error::Record {
                        key: name.clone(),
                        source,
                    })?;
                if change.revision_id() != id {
                    return Err(Error::WrongId { key: name });
                }
                require_canonical(&name, bytes, &encode(&change.to_record())?)?;
                // The change was just replayed on the stored base and its
                // canonical bytes match, which is everything `put_revision`
                // would check again by loading and decoding the base a
                // second time. Persist the validated bytes directly.
                if persist(&mut self.backend, &name, bytes, Dependencies::Stored)?
                    == Write::Different
                {
                    self.revision(id)?;
                    return Err(Self::noncanonical(name));
                }
            }
            RecordKey::Decision(id) => {
                let record: ResolutionRecord = decode(&name, bytes)?;
                let decision =
                    Resolution::from_record(&record).map_err(|source| Error::Record {
                        key: name.clone(),
                        source,
                    })?;
                if decision.id() != id {
                    return Err(Error::WrongId { key: name });
                }
                require_canonical(&name, bytes, &encode(&decision.to_record())?)?;
                self.put_decision(&decision)?;
            }
            RecordKey::Release {
                candidate,
                evidence,
            } => {
                let record: ReleaseRecord = decode(&name, bytes)?;
                if record.candidate != candidate || record.evidence != evidence {
                    return Err(Error::WrongId { key: name });
                }
                let (release, _) = Loader::new(&self.backend).verify_release(candidate, record)?;
                require_canonical(&name, bytes, &encode(&ReleaseRecord::of(&release))?)?;
                self.install_release(&release)?;
            }
        }
        Ok(())
    }
}
