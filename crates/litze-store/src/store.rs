//! Domain layer: validated records and candidate-keyed releases.
//!
//! Every record is a JSON file named `<kind>-<id>`. Reads recompute every
//! identity and check every link, so a damaged or misplaced file fails
//! closed. Writes go through [`persist`] and never replace a record.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;

use litze::{
    CandidateId, Change, CheckOutcome, CheckedCandidate, ComposeError, DecisionId, EvidenceId,
    RecordError, Resolution, ResolutionRecord, RevisionId, RevisionRecord, Snapshot,
    SnapshotRecord, TreeId, Verdict, compose_with,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::backend::{Backend, Dependencies, Write, persist};

mod transfer;

pub use transfer::RecordKey;

/// The release manifest format written by this version.
const RELEASE_FORMAT: u32 = 1;

/// Why a store operation failed.
#[derive(Debug)]
pub enum Error {
    /// The backend failed. The operation may or may not have taken effect.
    Io(io::Error),
    /// A requested record or a dependency is absent.
    Missing {
        /// The record name.
        key: String,
    },
    /// A record cannot be decoded.
    Malformed {
        /// The record name.
        key: String,
        /// What is wrong.
        reason: String,
    },
    /// A record decodes but fails Litze's validation.
    Record {
        /// The record name.
        key: String,
        /// The validation error.
        source: RecordError,
    },
    /// A record's content names a different identity than its file name.
    WrongId {
        /// The record name.
        key: String,
    },
    /// A record is valid alone but inconsistent with the records it names.
    Inconsistent {
        /// The record name.
        key: String,
        /// What is wrong.
        reason: &'static str,
    },
    /// A name in the store is not a record name.
    UnexpectedKey {
        /// The name.
        key: String,
    },
    /// The caller's arguments are unusable.
    InvalidInput {
        /// What is wrong.
        reason: &'static str,
    },
    /// The stored inputs do not compose.
    Compose(ComposeError),
    /// The stored inputs compose to another candidate than the one checked.
    CandidateMismatch {
        /// The checked candidate.
        checked: CandidateId,
        /// The candidate the stored inputs produce.
        composed: CandidateId,
    },
    /// No check ran, or a check failed.
    NotPassed,
    /// This candidate was already released with different evidence.
    ReleaseConflict {
        /// The candidate.
        candidate: CandidateId,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "storage error: {err}"),
            Self::Missing { key } => write!(f, "record {key} is missing"),
            Self::Malformed { key, reason } => write!(f, "record {key} is malformed: {reason}"),
            Self::Record { key, source } => write!(f, "record {key} is invalid: {source}"),
            Self::WrongId { key } => write!(f, "record {key} holds another identity"),
            Self::Inconsistent { key, reason } => write!(f, "record {key}: {reason}"),
            Self::UnexpectedKey { key } => write!(f, "unexpected name {key} in store"),
            Self::InvalidInput { reason } => write!(f, "invalid input: {reason}"),
            Self::Compose(err) => write!(f, "stored inputs do not compose: {err}"),
            Self::CandidateMismatch { checked, composed } => write!(
                f,
                "checked candidate {} but stored inputs compose to {}",
                checked.short(),
                composed.short()
            ),
            Self::NotPassed => f.write_str("checks did not run or did not all pass"),
            Self::ReleaseConflict { candidate } => write!(
                f,
                "candidate {} was already released with other evidence",
                candidate.short()
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Record { source, .. } => Some(source),
            Self::Compose(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// A verified release: a checked candidate and the exact inputs it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// The released candidate, which is also the release's key.
    pub candidate: CandidateId,
    /// Identity of the result. Use [`Store::restore`] to read its files.
    pub tree: TreeId,
    /// The evidence from the checks that passed.
    pub evidence: EvidenceId,
    /// The shared base.
    pub base: TreeId,
    /// The composed revisions, sorted.
    pub revisions: Vec<RevisionId>,
    /// The applied decisions, sorted.
    pub decisions: Vec<DecisionId>,
    /// Names of the passing checks, in the order they ran.
    pub checks: Vec<String>,
}

/// Every valid record in a store, each list sorted.
#[derive(Debug, PartialEq, Eq)]
pub struct Index {
    /// Stored snapshots.
    pub snapshots: Vec<TreeId>,
    /// Stored revisions.
    pub revisions: Vec<RevisionId>,
    /// Stored decisions.
    pub decisions: Vec<DecisionId>,
    /// Stored releases.
    pub releases: Vec<CandidateId>,
}

/// The stored form of a [`Release`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseRecord {
    format: u32,
    candidate: CandidateId,
    tree: TreeId,
    evidence: EvidenceId,
    base: TreeId,
    revisions: Vec<RevisionId>,
    decisions: Vec<DecisionId>,
    checks: Vec<String>,
}

impl ReleaseRecord {
    fn of(release: &Release) -> Self {
        Self {
            format: RELEASE_FORMAT,
            candidate: release.candidate,
            tree: release.tree,
            evidence: release.evidence,
            base: release.base,
            revisions: release.revisions.clone(),
            decisions: release.decisions.clone(),
            checks: release.checks.clone(),
        }
    }

    fn into_release(self) -> Release {
        Release {
            candidate: self.candidate,
            tree: self.tree,
            evidence: self.evidence,
            base: self.base,
            revisions: self.revisions,
            decisions: self.decisions,
            checks: self.checks,
        }
    }
}

fn tree_key(id: TreeId) -> String {
    format!("tree-{id}")
}

pub(crate) fn revision_key(id: RevisionId) -> String {
    format!("revision-{id}")
}

fn decision_key(id: DecisionId) -> String {
    format!("decision-{id}")
}

fn release_key(id: CandidateId) -> String {
    format!("release-{id}")
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(value).map_err(|err| Error::Io(io::Error::other(err)))
}

/// Sorts `ids` and rejects repeats.
fn sorted_unique<T: Copy + Ord>(ids: &[T]) -> Result<Vec<T>, Error> {
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    if sorted
        .windows(2)
        .any(|pair| matches!(pair, [a, b] if a == b))
    {
        return Err(Error::InvalidInput {
            reason: "an input is listed twice",
        });
    }
    Ok(sorted)
}

fn is_sorted_unique<T: Ord>(ids: &[T]) -> bool {
    ids.windows(2).all(|pair| matches!(pair, [a, b] if a < b))
}

/// Typed, validated records over a [`Backend`]. It keeps no cache: every
/// read rebuilds its result from the stored records.
#[derive(Debug)]
pub struct Store<B: Backend> {
    backend: B,
}

impl<B: Backend> Store<B> {
    /// Wraps `backend`.
    pub const fn new(backend: B) -> Self {
        Self { backend }
    }

    /// Returns the backend.
    pub fn into_backend(self) -> B {
        self.backend
    }

    /// The backend, for drivers and tests.
    pub const fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// A valid but differently encoded record cannot satisfy an exact retry.
    fn noncanonical(key: String) -> Error {
        Error::Inconsistent {
            key,
            reason: "stored bytes differ from the canonical encoding",
        }
    }

    /// Stores a snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the write fails or a validation error
    /// when a different record already holds the name.
    pub fn put_snapshot(&mut self, base: &Snapshot) -> Result<TreeId, Error> {
        let id = base.tree_id();
        if persist(
            &mut self.backend,
            &tree_key(id),
            &encode(&base.to_record())?,
            Dependencies::None,
        )? == Write::Different
        {
            self.snapshot(id)?;
            return Err(Self::noncanonical(tree_key(id)));
        }
        Ok(id)
    }

    /// Stores a revision whose base snapshot is already stored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Missing`] or a validation error for the base, and
    /// [`Error::Io`] when the write fails.
    pub fn put_revision(&mut self, change: &Change) -> Result<RevisionId, Error> {
        let mut loader = Loader::new(&self.backend);
        let base = loader.snapshot(change.base_tree())?;
        let record = change.to_record();
        let replayed = Change::from_record(&base, &record).map_err(|source| Error::Record {
            key: revision_key(change.revision_id()),
            source,
        })?;
        if replayed.revision_id() != change.revision_id() {
            return Err(Error::InvalidInput {
                reason: "the change does not survive a round trip",
            });
        }
        let id = change.revision_id();
        if persist(
            &mut self.backend,
            &revision_key(id),
            &encode(&record)?,
            Dependencies::Stored,
        )? == Write::Different
        {
            self.revision(id)?;
            return Err(Self::noncanonical(revision_key(id)));
        }
        Ok(id)
    }

    /// Stores a decision whose participating revisions are already stored
    /// on the decision's base.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Missing`] for an absent dependency,
    /// [`Error::Inconsistent`] when a participant has another base or the
    /// chosen side's name does not match, and [`Error::Io`] when the write
    /// fails.
    pub fn put_decision(&mut self, decision: &Resolution) -> Result<DecisionId, Error> {
        let id = decision.id();
        let key = decision_key(id);
        let record = decision.to_record();
        Resolution::from_record(&record).map_err(|source| Error::Record {
            key: key.clone(),
            source,
        })?;
        Loader::new(&self.backend).check_decision_links(&key, decision)?;
        if persist(
            &mut self.backend,
            &key,
            &encode(&record)?,
            Dependencies::Stored,
        )? == Write::Different
        {
            self.decision(id)?;
            return Err(Self::noncanonical(decision_key(id)));
        }
        Ok(id)
    }

    /// Loads and validates a snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Missing`] or a validation error.
    pub fn snapshot(&self, id: TreeId) -> Result<Snapshot, Error> {
        Loader::new(&self.backend).snapshot(id)
    }

    /// Loads a revision and replays it on its stored base.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Missing`] or a validation error for the revision or
    /// its base.
    pub fn revision(&self, id: RevisionId) -> Result<Change, Error> {
        Loader::new(&self.backend).revision(id)
    }

    /// Loads a decision and checks its participants.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Missing`] or a validation error for the decision or
    /// a dependency.
    pub fn decision(&self, id: DecisionId) -> Result<Resolution, Error> {
        Loader::new(&self.backend).decision(id)
    }

    /// Records an immutable release for a checked candidate.
    ///
    /// The candidate is recomposed only from stored records and must match
    /// the checked one. The candidate identity is the retry key: publishing
    /// again with the same inputs and evidence succeeds without change.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotPassed`] unless at least one check ran and all
    /// passed, [`Error::InvalidInput`] for repeated inputs, a load error for
    /// any stored input, [`Error::Compose`] or [`Error::CandidateMismatch`]
    /// when the inputs do not reproduce the candidate,
    /// [`Error::ReleaseConflict`] when the candidate was released with other
    /// evidence, and [`Error::Io`] when a write fails.
    pub fn publish(
        &mut self,
        checked: &CheckedCandidate<'_>,
        base: TreeId,
        revisions: &[RevisionId],
        decisions: &[DecisionId],
    ) -> Result<Release, Error> {
        let verdict = checked.verdict();
        if verdict.outcomes.is_empty() || !verdict.passed() {
            return Err(Error::NotPassed);
        }
        let revisions = sorted_unique(revisions)?;
        let decisions = sorted_unique(decisions)?;
        let candidate = checked.candidate_id();
        let key = release_key(candidate);

        let tree = Loader::new(&self.backend)
            .replay(&key, base, &revisions, &decisions, candidate)?
            .tree_id();
        let release = Release {
            candidate,
            tree,
            evidence: checked.evidence_id(),
            base,
            revisions,
            decisions,
            checks: verdict
                .outcomes
                .iter()
                .map(|outcome| outcome.check.clone())
                .collect(),
        };
        self.install_release(&release)?;
        Ok(release)
    }

    /// Installs a validated release, or confirms an identical one durably.
    /// Shared by local publication and replication so both classify an
    /// occupied slot the same way.
    fn install_release(&mut self, release: &Release) -> Result<(), Error> {
        let candidate = release.candidate;
        let key = release_key(candidate);
        let bytes = encode(&ReleaseRecord::of(release))?;
        if persist(&mut self.backend, &key, &bytes, Dependencies::Stored)? == Write::Different {
            let existing = self.release(candidate)?;
            if existing == *release {
                return Err(Self::noncanonical(key));
            }
            // Another writer may have linked a valid competing release
            // without making the name durable. Confirm it before reporting it.
            self.backend.sync_dir()?;
            return Err(Error::ReleaseConflict { candidate });
        }
        Ok(())
    }

    /// Loads a release and replays its inputs to confirm its tree and
    /// evidence. Checks do not run again.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Missing`] or a validation error for the release or
    /// any input.
    pub fn release(&self, id: CandidateId) -> Result<Release, Error> {
        self.restore(id).map(|(release, _)| release)
    }

    /// Reconstructs the released files and their receipt from stored inputs.
    /// The result can be forked immediately. Call [`Self::put_snapshot`] to
    /// save it as the base for a new generation of revisions.
    ///
    /// # Errors
    /// Returns the same validation errors as [`Self::release`]. No files
    /// are returned if the recorded evidence or any input fails validation.
    pub fn restore(&self, id: CandidateId) -> Result<(Release, Snapshot), Error> {
        Loader::new(&self.backend).release(id)
    }

    /// Validates every record and lists them, sorted. Any unknown name or
    /// invalid record fails the whole rebuild. Private stages are skipped.
    ///
    /// Stop writers for the duration of this scan. Directory enumeration
    /// does not give a consistent snapshot during concurrent installations.
    /// Reads can see installed names before the writer confirms durability.
    /// Retry an interrupted write to obtain a durable acknowledgement.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnexpectedKey`] or the first validation error.
    pub fn rebuild(&self) -> Result<Index, Error> {
        self.validate_all(false).map(|(index, _)| index)
    }

    /// The backend, for crate-internal drivers.
    pub(crate) const fn backend(&self) -> &B {
        &self.backend
    }

    /// Mark every decision participant and release input while validating
    /// the store. Require canonical bytes before allowing any deletion.
    pub(crate) fn reachable(&self) -> Result<(Index, BTreeSet<RevisionId>), Error> {
        let mut referenced = BTreeSet::new();
        let (index, _) = self.validate_pass(true, |ids| referenced.extend(ids.iter().copied()))?;
        Ok((index, referenced))
    }

    fn validate_all(&self, require_canonical: bool) -> Result<(Index, Vec<EvidenceId>), Error> {
        self.validate_pass(require_canonical, |_| {})
    }

    /// Validate in dependency order. Only the collector needs to remember
    /// references. Rebuilding and synchronizing avoid allocating a mark set.
    fn validate_pass(
        &self,
        require_canonical: bool,
        mut mark: impl FnMut(&[RevisionId]),
    ) -> Result<(Index, Vec<EvidenceId>), Error> {
        let mut snapshots = BTreeSet::new();
        let mut revisions = BTreeSet::new();
        let mut decisions = BTreeSet::new();
        let mut releases = BTreeSet::new();
        for key in self.backend.keys()? {
            let unexpected = || Error::UnexpectedKey { key: key.clone() };
            let (kind, hex) = key.split_once('-').ok_or_else(unexpected)?;
            let parsed = match kind {
                "tree" => hex.parse().map(|id| snapshots.insert(id)),
                "revision" => hex.parse().map(|id| revisions.insert(id)),
                "decision" => hex.parse().map(|id| decisions.insert(id)),
                "release" => hex.parse().map(|id| releases.insert(id)),
                _ => return Err(unexpected()),
            };
            parsed.map_err(|_| unexpected())?;
        }

        let mut loader = Loader::new(&self.backend);
        loader.require_canonical = require_canonical;
        for &id in &snapshots {
            loader.snapshot(id)?;
        }
        for &id in &revisions {
            loader.revision(id)?;
        }
        for &id in &decisions {
            mark(loader.decision(id)?.participants());
        }
        let mut evidence = Vec::with_capacity(releases.len());
        for &id in &releases {
            let (release, _) = loader.release(id)?;
            mark(&release.revisions);
            evidence.push(release.evidence);
        }
        let index = Index {
            snapshots: snapshots.into_iter().collect(),
            revisions: revisions.into_iter().collect(),
            decisions: decisions.into_iter().collect(),
            releases: releases.into_iter().collect(),
        };
        Ok((index, evidence))
    }
}

/// Read-only validation with a cache scoped to one operation, so a base is
/// decoded once however many revisions build on it.
struct Loader<'a, B> {
    backend: &'a B,
    require_canonical: bool,
    snapshots: BTreeMap<TreeId, Snapshot>,
    changes: BTreeMap<RevisionId, Change>,
    decisions: BTreeMap<DecisionId, Resolution>,
}

impl<'a, B: Backend> Loader<'a, B> {
    const fn new(backend: &'a B) -> Self {
        Self {
            backend,
            require_canonical: false,
            snapshots: BTreeMap::new(),
            changes: BTreeMap::new(),
            decisions: BTreeMap::new(),
        }
    }

    fn load<T: DeserializeOwned + Serialize>(&self, key: &str) -> Result<T, Error> {
        let bytes = self.backend.read(key)?.ok_or_else(|| Error::Missing {
            key: key.to_string(),
        })?;
        let record: T = serde_json::from_slice(&bytes).map_err(|err| Error::Malformed {
            key: key.to_string(),
            reason: err.to_string(),
        })?;
        if self.require_canonical && encode(&record)? != bytes {
            return Err(Store::<B>::noncanonical(key.to_owned()));
        }
        Ok(record)
    }

    fn snapshot(&mut self, id: TreeId) -> Result<Snapshot, Error> {
        if let Some(snapshot) = self.snapshots.get(&id) {
            return Ok(snapshot.clone());
        }
        let key = tree_key(id);
        let record: SnapshotRecord = self.load(&key)?;
        let snapshot = Snapshot::from_record(&record).map_err(|source| Error::Record {
            key: key.clone(),
            source,
        })?;
        if snapshot.tree_id() != id {
            return Err(Error::WrongId { key });
        }
        // Snapshot replay also accepts different file order and binary
        // spellings. Peers must agree on exact bytes before skipping a key.
        if self.require_canonical && snapshot.to_record() != record {
            return Err(Store::<B>::noncanonical(key));
        }
        self.snapshots.insert(id, snapshot.clone());
        Ok(snapshot)
    }

    fn revision(&mut self, id: RevisionId) -> Result<Change, Error> {
        if let Some(change) = self.changes.get(&id) {
            return Ok(change.clone());
        }
        let key = revision_key(id);
        let record: RevisionRecord = self.load(&key)?;
        if record.revision != id {
            return Err(Error::WrongId { key });
        }
        let base = self.snapshot(record.base)?;
        let change =
            Change::from_record(&base, &record).map_err(|source| Error::Record { key, source })?;
        self.changes.insert(id, change.clone());
        Ok(change)
    }

    fn decision(&mut self, id: DecisionId) -> Result<Resolution, Error> {
        if let Some(decision) = self.decisions.get(&id) {
            return Ok(decision.clone());
        }
        let key = decision_key(id);
        let record: ResolutionRecord = self.load(&key)?;
        let decision = Resolution::from_record(&record).map_err(|source| Error::Record {
            key: key.clone(),
            source,
        })?;
        if decision.id() != id {
            return Err(Error::WrongId { key });
        }
        self.check_decision_links(&key, &decision)?;
        self.decisions.insert(id, decision.clone());
        Ok(decision)
    }

    /// Every participant must be stored on the decision's base, and the
    /// chosen side must name the chosen revision's change.
    fn check_decision_links(&mut self, key: &str, decision: &Resolution) -> Result<(), Error> {
        let inconsistent = |reason| Error::Inconsistent {
            key: key.to_string(),
            reason,
        };
        self.snapshot(decision.base())?;
        for &participant in decision.participants() {
            let change = self.revision(participant)?;
            if change.base_tree() != decision.base() {
                return Err(inconsistent("a participant has another base"));
            }
            if participant == decision.chosen() && change.name() != decision.side() {
                return Err(inconsistent("the side does not name the chosen revision"));
            }
        }
        Ok(())
    }

    /// Recomposes stored inputs and materializes the candidate once.
    fn replay(
        &mut self,
        key: &str,
        base: TreeId,
        revisions: &[RevisionId],
        decisions: &[DecisionId],
        candidate: CandidateId,
    ) -> Result<Snapshot, Error> {
        let snapshot = self.snapshot(base)?;
        let mut changes = Vec::with_capacity(revisions.len());
        for &id in revisions {
            let change = self.revision(id)?;
            if change.base_tree() != base {
                return Err(Error::Inconsistent {
                    key: key.to_string(),
                    reason: "a revision has another base",
                });
            }
            changes.push(change);
        }
        let resolutions = decisions
            .iter()
            .map(|&id| self.decision(id))
            .collect::<Result<Vec<_>, _>>()?;
        let composed = compose_with(&snapshot, &changes, &resolutions).map_err(Error::Compose)?;
        if composed.id() != candidate {
            return Err(Error::CandidateMismatch {
                checked: candidate,
                composed: composed.id(),
            });
        }
        if composed.decisions() != decisions {
            return Err(Error::Inconsistent {
                key: key.to_string(),
                reason: "not every decision was applied",
            });
        }
        Ok(composed.materialize())
    }

    fn release(&mut self, id: CandidateId) -> Result<(Release, Snapshot), Error> {
        let key = release_key(id);
        let record: ReleaseRecord = self.load(&key)?;
        self.verify_release(id, record)
    }

    /// Validates a release manifest filed under `id` against stored inputs:
    /// recomposes the candidate, materializes its tree and recomputes the
    /// evidence from the recorded passing checks.
    fn verify_release(
        &mut self,
        id: CandidateId,
        record: ReleaseRecord,
    ) -> Result<(Release, Snapshot), Error> {
        let key = release_key(id);
        let malformed = |reason: &str| Error::Malformed {
            key: key.clone(),
            reason: reason.to_string(),
        };
        if record.format != RELEASE_FORMAT {
            return Err(malformed("unsupported release format"));
        }
        if record.candidate != id {
            return Err(Error::WrongId { key });
        }
        if !is_sorted_unique(&record.revisions) || !is_sorted_unique(&record.decisions) {
            return Err(malformed("inputs are not sorted and unique"));
        }
        if record.checks.is_empty() {
            return Err(malformed("no checks recorded"));
        }
        let tree = self.replay(&key, record.base, &record.revisions, &record.decisions, id)?;
        let inconsistent = |reason| Error::Inconsistent {
            key: key.clone(),
            reason,
        };
        if tree.tree_id() != record.tree {
            return Err(inconsistent("the inputs produce another tree"));
        }
        let verdict = Verdict {
            outcomes: record
                .checks
                .iter()
                .map(|check| CheckOutcome {
                    check: check.clone(),
                    result: Ok(()),
                })
                .collect(),
        };
        if EvidenceId::from_verdict(id, &verdict) != record.evidence {
            return Err(inconsistent("the evidence does not match the checks"));
        }
        Ok((record.into_release(), tree))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_unique_rejects_repeats() {
        assert_eq!(sorted_unique(&[3, 1, 2]).ok(), Some(vec![1, 2, 3]));
        assert!(matches!(
            sorted_unique(&[1, 1]),
            Err(Error::InvalidInput { .. })
        ));
    }

    #[test]
    fn release_record_round_trips() -> Result<(), serde_json::Error> {
        let release = Release {
            candidate: CandidateId::from_bytes([1; 32]),
            tree: TreeId::from_bytes([2; 32]),
            evidence: EvidenceId::from_bytes([3; 32]),
            base: TreeId::from_bytes([4; 32]),
            revisions: vec![RevisionId::from_bytes([5; 32])],
            decisions: Vec::new(),
            checks: vec!["build".to_string()],
        };
        let bytes = serde_json::to_vec(&ReleaseRecord::of(&release))?;
        let back: ReleaseRecord = serde_json::from_slice(&bytes)?;
        assert_eq!(back.into_release(), release);
        Ok(())
    }
}
