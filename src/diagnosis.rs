//! Explore combinations of parallel changes under an explicit check budget.
//!
//! [`diagnose`] composes selections of changes with the real [`compose`] and
//! runs one caller-defined [`Check`] on each composable candidate. The empty
//! selection runs the check on the base itself, so a broken base is visible.
//!
//! The search never assumes that failures are monotone: a third change can
//! fix a failure caused by two others. A selection counts as a *proven*
//! minimal failure only when every proper subset was tested and passed, and
//! as a *proven* largest passing selection only when no selection with
//! more changes could pass. Ties are possible. Unproven results appear
//! separately, along with counts of untested selections.
//!
//! Without moves, two disagreeing writes always conflict when combined.
//! An edit can follow a rename, even when two destinations disagree. When
//! moves are present we use only conflicts observed during composition.
//!
//! The budget counts evaluated selections: each costs one composition and,
//! when it composes cleanly, one check run. A zero budget evaluates nothing.
//!
//! ```
//! use litze::diagnosis::{diagnose, Status};
//! use litze::{Check, Snapshot};
//!
//! let base = Snapshot::new([("attempts", "2"), ("timeout", "2"), ("docs", "")]);
//! let mut a = base.fork("a");
//! a.write("attempts", "3");
//! let mut b = base.fork("b");
//! b.write("timeout", "3");
//! let mut c = base.fork("c");
//! c.write("docs", "retry notes");
//! let check = Check::new("deadline", |view| {
//!     let n = |p| view.read_str(p).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
//!     if n("attempts") * n("timeout") <= 6 { Ok(()) } else { Err("too slow".into()) }
//! });
//!
//! let report = diagnose(&base, &[a.change(), b.change(), c.change()], &check, 8).unwrap();
//! assert!(report.complete);
//! assert_eq!(report.minimal_failing, [["a", "b"]]);
//! assert_eq!(report.largest_passing, [vec!["a", "c"], vec!["b", "c"]]);
//! assert_eq!(report.base, Some(Status::Pass));
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;

use crate::{
    Change, Check, ComposeError, Conflict, Edit, Snapshot, SnapshotId, View, compose, verify,
};

/// How many untested selections [`Diagnosis::next`] lists at most.
const NEXT_LIMIT: usize = 5;
/// Largest selection whose proper subsets are enumerated for a proof.
const MAX_PROOF_SIZE: usize = 16;
/// Bit sets of changes fit into a `u64` up to this many changes.
const BITSET_LIMIT: usize = 63;
/// Search steps allowed without evaluating or proposing a selection.
const IDLE_STEP_LIMIT: u64 = 1 << 22;
/// Recursion steps allowed when counting conflict-free selections.
const COUNT_WORK_LIMIT: usize = 1 << 16;

/// The result of evaluating one selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// The selection composed and the check passed.
    Pass,
    /// The selection composed and the check rejected it.
    Fail,
    /// The selection did not compose; the check did not run.
    Conflict,
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Conflict => "conflict",
        })
    }
}

/// One conflicting path found while composing a selection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConflictDetail {
    /// The contested path.
    pub path: String,
    /// Display name of the observed [conflict kind](crate::ConflictKind).
    pub kind: String,
    /// The selected changes that touch the path, sorted by name.
    pub sides: Vec<String>,
}

/// One evaluated selection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Record {
    /// The selected change names, sorted. Empty means the base alone.
    pub changes: Vec<String>,
    /// Whether the selection passed, failed or conflicted.
    pub status: Status,
    /// The check's rejection reason when the status is `fail`.
    pub reason: Option<String>,
    /// Every conflicting path when the status is `conflict`, sorted by path.
    pub conflicts: Vec<ConflictDetail>,
    /// Position in evaluation order, starting at 0.
    pub order: usize,
}

/// A path on which some input changes disagree, learned from composition.
///
/// Any selection that contains changes from two different groups conflicts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct KnownConflict {
    /// The contested path.
    pub path: String,
    /// `edit/edit`, `add/add` or `delete/edit` for the whole input set.
    pub kind: String,
    /// Changes grouped by identical edit; names and groups sorted.
    pub groups: Vec<Vec<String>>,
}

/// The outcome of [`diagnose`].
///
/// Every selection is a sorted list of change names. Lists of selections are
/// sorted by size, then by names, so the result does not depend on the order
/// of the input changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diagnosis {
    /// The check's name.
    pub check: String,
    /// Every input change name, sorted.
    pub changes: Vec<String>,
    /// The budget: the most selections that may be evaluated.
    pub budget: usize,
    /// Selections evaluated (the length of `records`).
    pub evaluated: usize,
    /// How often the check ran. Conflicting selections do not run it.
    pub checks_run: usize,
    /// Number of possible selections, `2^n`, or `None` when `n >= 64`.
    pub total: Option<u64>,
    /// Selections known to conflict, evaluated or inferred, when countable.
    pub conflicting: Option<u64>,
    /// Selections whose outcome is unknown, or `None` when too many to count.
    pub untested: Option<u64>,
    /// `untested` split by selection size (index = number of changes), when
    /// it can be counted exactly.
    pub untested_by_size: Option<Vec<u64>>,
    /// Whether every selection was evaluated or is a known conflict. Only then
    /// are the `minimal_failing` and `largest_passing` lists exhaustive.
    pub complete: bool,
    /// Status of the empty selection: the base alone. `None` if not evaluated.
    pub base: Option<Status>,
    /// Status of the selection of all changes. `None` if not evaluated.
    pub full: Option<Status>,
    /// Paths on which the changes disagree, as far as composition revealed.
    pub conflicts: Vec<KnownConflict>,
    /// Every evaluated selection.
    pub records: Vec<Record>,
    /// Failing selections whose proper subsets were all tested and passed.
    pub minimal_failing: Vec<Vec<String>>,
    /// Failing selections with no known failing proper subset but at least
    /// one untested proper subset.
    pub possible_minimal_failing: Vec<Vec<String>>,
    /// Passing selections with the greatest number of changes.
    pub largest_passing: Vec<Vec<String>>,
    /// Largest passes seen when an untested selection could be larger.
    pub possible_largest_passing: Vec<Vec<String>>,
    /// Untested selections the search would evaluate next, in priority order.
    pub next: Vec<Vec<String>>,
    /// Plain-language remarks about the base, conflicts and completeness.
    pub notes: Vec<String>,
}

/// Why [`diagnose`] could not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiagnosisError {
    /// Two input changes share a name.
    DuplicateChange {
        /// The repeated name.
        name: String,
    },
    /// An input change was made against a different snapshot.
    BaseMismatch {
        /// The change's name.
        change: String,
        /// The base passed to [`diagnose`].
        expected: SnapshotId,
        /// The base the change was made against.
        found: SnapshotId,
    },
    /// Composition failed for a reason other than a conflict. Validation
    /// should make this unreachable.
    Compose(ComposeError),
}

impl fmt::Display for DiagnosisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateChange { name } => write!(f, "change {name} was given twice"),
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
            Self::Compose(err) => write!(f, "composition failed: {err}"),
        }
    }
}

impl std::error::Error for DiagnosisError {}

/// Search the selections of `changes` for failing and passing combinations,
/// evaluating at most `budget` selections.
///
/// The empty selection runs `check` on `base`; every other selection runs it
/// on the composed candidate. The search goes in this order: the full
/// selection, the base, a reduction of a failing selection towards a small
/// failing core, proofs for that core, the full selection minus one change
/// (or maximal conflict-free selections when the full selection conflicts),
/// proofs for large passing selections, and finally every remaining
/// selection by ascending size.
///
/// # Errors
///
/// Returns [`DiagnosisError`] when two changes share a name or a change was
/// made against another base. No check runs in that case.
pub fn diagnose(
    base: &Snapshot,
    changes: &[Change],
    check: &Check,
    budget: usize,
) -> Result<Diagnosis, DiagnosisError> {
    let ordered = validate(base, changes)?;
    let mut search = Search::new(base, ordered, check, budget);
    search.run()?;
    Ok(search.finish())
}

fn validate<'a>(base: &Snapshot, changes: &'a [Change]) -> Result<Vec<&'a Change>, DiagnosisError> {
    let mut ordered: Vec<&Change> = changes.iter().collect();
    ordered.sort_by(|a, b| a.name().cmp(b.name()));
    for pair in ordered.windows(2) {
        if let [a, b] = pair {
            if a.name() == b.name() {
                return Err(DiagnosisError::DuplicateChange {
                    name: a.name().to_string(),
                });
            }
        }
    }
    for change in &ordered {
        if change.base_tree() != base.tree_id() {
            return Err(DiagnosisError::BaseMismatch {
                change: change.name().to_owned(),
                expected: base.id(),
                found: change.base(),
            });
        }
    }
    Ok(ordered)
}

/// Conflict structure learned from composition results.
#[derive(Default)]
struct Known {
    /// Per path, the distinct edits and the changes that made each of them.
    paths: BTreeMap<String, Vec<(Edit, BTreeSet<usize>)>>,
    /// Per change, the `(path id, group id)` pairs it belongs to.
    membership: Vec<Vec<(usize, usize)>>,
    /// Cached neighbour masks for small selections.
    neighbours: Vec<u64>,
}

impl Known {
    fn learn(&mut self, conflicts: &[Conflict], index: &BTreeMap<String, usize>, n: usize) {
        for conflict in conflicts {
            let groups = self.paths.entry(conflict.path.clone()).or_default();
            for (name, edit) in &conflict.sides {
                let Some(&change) = index.get(name) else {
                    continue;
                };
                if let Some((_, members)) = groups.iter_mut().find(|(known, _)| known == edit) {
                    members.insert(change);
                } else {
                    groups.push((edit.clone(), BTreeSet::from([change])));
                }
            }
        }
        self.membership = vec![Vec::new(); n];
        for (path_id, groups) in self.paths.values().enumerate() {
            for (group_id, (_, members)) in groups.iter().enumerate() {
                for &change in members {
                    if let Some(slot) = self.membership.get_mut(change) {
                        slot.push((path_id, group_id));
                    }
                }
            }
        }
        if n <= BITSET_LIMIT {
            self.neighbours = self.adjacency(n);
        }
    }

    fn is_empty(&self) -> bool {
        self.paths.values().all(|groups| groups.len() < 2)
    }

    /// Whether the selection is known to conflict.
    fn conflicts(&self, selection: &[usize]) -> bool {
        if self.paths.is_empty() {
            return false;
        }
        if !self.neighbours.is_empty() {
            return conflicting(mask(selection), &self.neighbours);
        }
        let mut hits: Vec<(usize, usize)> = selection
            .iter()
            .filter_map(|change| self.membership.get(*change))
            .flatten()
            .copied()
            .collect();
        hits.sort_unstable();
        hits.windows(2)
            .any(|pair| matches!(pair, [a, b] if a.0 == b.0 && a.1 != b.1))
    }

    /// Whether `change` can join the selection described by `chosen`, a map
    /// from path id to group id.
    fn compatible(&self, chosen: &BTreeMap<usize, usize>, change: usize) -> bool {
        self.membership.get(change).is_none_or(|slots| {
            slots
                .iter()
                .all(|(path, group)| chosen.get(path).is_none_or(|g| g == group))
        })
    }

    fn join(&self, chosen: &mut BTreeMap<usize, usize>, change: usize) {
        if let Some(slots) = self.membership.get(change) {
            for &(path, group) in slots {
                chosen.insert(path, group);
            }
        }
    }

    /// Adjacency bit sets for up to [`BITSET_LIMIT`] changes.
    fn adjacency(&self, n: usize) -> Vec<u64> {
        let mut adj = vec![0u64; n];
        for groups in self.paths.values() {
            for (i, (_, left)) in groups.iter().enumerate() {
                for (_, right) in groups.iter().skip(i + 1) {
                    for &a in left {
                        for &b in right {
                            if let Some(slot) = adj.get_mut(a) {
                                *slot |= bit(b);
                            }
                            if let Some(slot) = adj.get_mut(b) {
                                *slot |= bit(a);
                            }
                        }
                    }
                }
            }
        }
        adj
    }
}

struct Outcome {
    order: usize,
    status: Status,
    reason: Option<String>,
    conflicts: Vec<ConflictDetail>,
}

enum Supersets {
    /// A proper superset is known to pass.
    NotLargest,
    /// Every proper superset is known to fail or conflict except these.
    Unknown(Vec<Vec<usize>>),
    /// More unknown supersets than the limit, or too many steps.
    TooMany,
}

struct Search<'a> {
    base: &'a Snapshot,
    changes: Vec<&'a Change>,
    names: Vec<String>,
    index: BTreeMap<String, usize>,
    check: &'a Check,
    budget: usize,
    records: BTreeMap<Vec<usize>, Outcome>,
    checks_run: usize,
    infer_conflicts: bool,
    known: Known,
    next: Vec<Vec<usize>>,
    idle: u64,
    idle_limit_hit: bool,
}

impl<'a> Search<'a> {
    fn new(base: &'a Snapshot, changes: Vec<&'a Change>, check: &'a Check, budget: usize) -> Self {
        let names: Vec<String> = changes.iter().map(|c| c.name().to_string()).collect();
        let index = names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.clone(), i))
            .collect();
        Self {
            base,
            infer_conflicts: changes
                .iter()
                .all(|change| change.renames().next().is_none()),
            changes,
            names,
            index,
            check,
            budget,
            records: BTreeMap::new(),
            checks_run: 0,
            known: Known::default(),
            next: Vec::new(),
            idle: 0,
            idle_limit_hit: false,
        }
    }

    fn n(&self) -> usize {
        self.changes.len()
    }

    fn remaining(&self) -> usize {
        self.budget.saturating_sub(self.records.len())
    }

    fn saturated(&self) -> bool {
        self.idle_limit_hit || (self.remaining() == 0 && self.next.len() >= NEXT_LIMIT)
    }

    fn tick(&mut self) -> bool {
        self.idle = self.idle.saturating_add(1);
        if self.idle > IDLE_STEP_LIMIT {
            self.idle_limit_hit = true;
        }
        !self.idle_limit_hit
    }

    fn status(&self, selection: &[usize]) -> Option<Status> {
        self.records
            .get(selection)
            .map(|outcome| outcome.status)
            .or_else(|| self.known.conflicts(selection).then_some(Status::Conflict))
    }

    fn base_fails(&self) -> bool {
        self.status(&[]) == Some(Status::Fail)
    }

    /// Returns the known or newly evaluated status, or `None` when the budget
    /// is spent; the selection is then remembered in `next`.
    fn eval(&mut self, selection: &[usize]) -> Result<Option<Status>, DiagnosisError> {
        if let Some(status) = self.status(selection) {
            return Ok(Some(status));
        }
        if self.remaining() == 0 {
            if self.next.len() < NEXT_LIMIT && !self.next.iter().any(|s| s == selection) {
                self.next.push(selection.to_vec());
                self.idle = 0;
            }
            return Ok(None);
        }
        self.idle = 0;
        let outcome = self.evaluate(selection)?;
        let status = outcome.status;
        self.records.insert(selection.to_vec(), outcome);
        Ok(Some(status))
    }

    fn evaluate(&mut self, selection: &[usize]) -> Result<Outcome, DiagnosisError> {
        let order = self.records.len();
        if selection.is_empty() {
            let verdict = verify(self.base, &[self.check]);
            return Ok(self.checked(order, &verdict));
        }
        let selected: Vec<Change> = selection
            .iter()
            .filter_map(|i| self.changes.get(*i).map(|c| (*c).clone()))
            .collect();
        match compose(self.base, &selected) {
            Ok(candidate) => {
                let verdict = verify(&candidate, &[self.check]);
                Ok(self.checked(order, &verdict))
            }
            Err(ComposeError::Conflicts(conflicts)) => {
                let n = self.n();
                if self.infer_conflicts {
                    self.known.learn(&conflicts, &self.index, n);
                }
                Ok(Outcome {
                    order,
                    status: Status::Conflict,
                    reason: None,
                    conflicts: conflicts
                        .iter()
                        .map(|c| ConflictDetail {
                            path: c.path.clone(),
                            kind: c.kind.to_string(),
                            sides: c.sides.iter().map(|(name, _)| name.clone()).collect(),
                        })
                        .collect(),
                })
            }
            Err(other) => Err(DiagnosisError::Compose(other)),
        }
    }

    fn checked(&mut self, order: usize, verdict: &crate::Verdict) -> Outcome {
        self.checks_run = self.checks_run.saturating_add(1);
        let reason = verdict
            .failures()
            .next()
            .and_then(|outcome| outcome.result.clone().err());
        Outcome {
            order,
            status: if verdict.passed() {
                Status::Pass
            } else {
                Status::Fail
            },
            reason,
            conflicts: Vec::new(),
        }
    }

    fn run(&mut self) -> Result<(), DiagnosisError> {
        let all: Vec<usize> = (0..self.n()).collect();
        let full = self.eval(&all)?;
        self.eval(&[])?;
        self.refine()?;
        self.large_selections(full)?;
        self.refine()?;
        self.prove_largest()?;
        self.exhaustive()
    }

    /// Reduce failing selections towards small failing cores and try to
    /// prove that they are minimal.
    fn refine(&mut self) -> Result<(), DiagnosisError> {
        let mut processed: BTreeSet<Vec<usize>> = BTreeSet::new();
        while !self.base_fails() && !self.saturated() {
            let mut failing: Vec<&Vec<usize>> = self
                .records
                .iter()
                .filter(|(_, o)| o.status == Status::Fail)
                .map(|(s, _)| s)
                .collect();
            failing.sort_by_key(|s| s.len());
            let Some(start) = failing
                .into_iter()
                .find(|s| !processed.contains(*s) && !self.has_failing_proper_subset(s))
                .cloned()
            else {
                break;
            };
            processed.insert(start.clone());
            let core = self.reduce(start)?;
            processed.insert(core.clone());
            self.prove_minimal(&core)?;
        }
        Ok(())
    }

    fn has_failing_proper_subset(&self, selection: &[usize]) -> bool {
        self.records.iter().any(|(s, o)| {
            o.status == Status::Fail && s.len() < selection.len() && is_subset(s, selection)
        })
    }

    /// Delta debugging on complements: drop chunks while the rest still
    /// fails. This only steers the search; it proves nothing by itself.
    fn reduce(&mut self, start: Vec<usize>) -> Result<Vec<usize>, DiagnosisError> {
        let mut current = start;
        let mut parts = 2usize;
        while current.len() >= 2 {
            let mut reduced = false;
            for chunk in split(&current, parts) {
                let rest: Vec<usize> = current
                    .iter()
                    .copied()
                    .filter(|c| chunk.binary_search(c).is_err())
                    .collect();
                match self.eval(&rest)? {
                    Some(Status::Fail) => {
                        current = rest;
                        parts = parts.saturating_sub(1).max(2);
                        reduced = true;
                        break;
                    }
                    Some(_) => {}
                    None => return Ok(current),
                }
            }
            if !reduced {
                if parts >= current.len() {
                    break;
                }
                parts = parts.saturating_mul(2).min(current.len());
            }
        }
        Ok(current)
    }

    /// Evaluate the untested proper subsets of a failing core, if the budget
    /// can cover all of them.
    fn prove_minimal(&mut self, core: &[usize]) -> Result<(), DiagnosisError> {
        // A proof needs every proper subset. Avoid allocating all 65,535
        // subsets of 16 changes if the budget cannot cover them.
        if core.len() > MAX_PROOF_SIZE || (1usize << core.len()) > self.budget {
            return Ok(());
        }
        let mut unknown = Vec::new();
        for subset in proper_subsets(core) {
            match self.status(&subset) {
                Some(Status::Fail) => return Ok(()),
                Some(_) => {}
                None => unknown.push(subset),
            }
        }
        let remaining = self.remaining();
        if remaining > 0 && unknown.len() > remaining {
            return Ok(());
        }
        for subset in unknown {
            match self.eval(&subset)? {
                Some(Status::Fail) => return Ok(()),
                None if self.saturated() => return Ok(()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Large selections are candidates for the largest passing ones: the
    /// full selection minus one change, or, when the full selection
    /// conflicts, greedy maximal conflict-free selections.
    fn large_selections(&mut self, full: Option<Status>) -> Result<(), DiagnosisError> {
        match full {
            Some(Status::Fail) => {
                for left_out in 0..self.n() {
                    if self.saturated() {
                        break;
                    }
                    let selection: Vec<usize> = (0..self.n()).filter(|c| *c != left_out).collect();
                    self.eval(&selection)?;
                }
            }
            Some(Status::Conflict) if !self.known.is_empty() => {
                let mut seen = BTreeSet::new();
                for seed in 0..self.n() {
                    if self.saturated() {
                        break;
                    }
                    let Some(selection) = self.greedy_from(seed) else {
                        break;
                    };
                    if seen.insert(selection.clone()) {
                        self.eval(&selection)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn greedy_from(&mut self, seed: usize) -> Option<Vec<usize>> {
        let mut chosen = BTreeMap::new();
        self.known.join(&mut chosen, seed);
        let mut selection = vec![seed];
        for change in 0..self.n() {
            if !self.tick() {
                return None;
            }
            if change != seed && self.known.compatible(&chosen, change) {
                self.known.join(&mut chosen, change);
                selection.push(change);
            }
        }
        selection.sort_unstable();
        Some(selection)
    }

    /// Try to prove passing selections largest by evaluating their untested
    /// proper supersets when the budget covers all of them.
    fn prove_largest(&mut self) -> Result<(), DiagnosisError> {
        let mut passing: Vec<Vec<usize>> = self
            .records
            .iter()
            .filter(|(_, o)| o.status == Status::Pass)
            .map(|(s, _)| s.clone())
            .collect();
        passing.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        for selection in passing {
            let remaining = self.remaining();
            if remaining == 0 || self.saturated() {
                break;
            }
            let Supersets::Unknown(mut unknown) = self.supersets(&selection, remaining) else {
                continue;
            };
            unknown.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
            for superset in unknown {
                if self.eval(&superset)? == Some(Status::Pass) {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Walk the proper supersets of `selection`, skipping known conflicts
    /// with everything above them.
    fn supersets(&mut self, selection: &[usize], limit: usize) -> Supersets {
        let extras: Vec<usize> = (0..self.n())
            .filter(|c| selection.binary_search(c).is_err())
            .collect();
        let mut stack = vec![(selection.to_vec(), 0usize)];
        let mut unknown = Vec::new();
        while let Some((current, from)) = stack.pop() {
            for (position, &extra) in extras.iter().enumerate().skip(from) {
                if !self.tick() {
                    return Supersets::TooMany;
                }
                let superset = with(&current, extra);
                match self.status(&superset) {
                    Some(Status::Conflict) => {}
                    Some(Status::Pass) => return Supersets::NotLargest,
                    Some(Status::Fail) => stack.push((superset, position.saturating_add(1))),
                    None => {
                        if unknown.len() >= limit {
                            return Supersets::TooMany;
                        }
                        unknown.push(superset.clone());
                        stack.push((superset, position.saturating_add(1)));
                    }
                }
            }
        }
        Supersets::Unknown(unknown)
    }

    /// Every remaining selection by ascending size, skipping known
    /// conflicts. Failures found here have all smaller subsets tested.
    fn exhaustive(&mut self) -> Result<(), DiagnosisError> {
        let n = self.n();
        for size in 0..=n {
            if self.saturated() {
                break;
            }
            let mut current: Vec<usize> = Vec::with_capacity(size);
            let mut from = 0usize;
            loop {
                if self.saturated() {
                    return Ok(());
                }
                if current.len() == size {
                    if self.status(&current).is_none() {
                        self.eval(&current)?;
                    } else if !self.tick() {
                        return Ok(());
                    }
                    match current.pop() {
                        Some(last) => from = last.saturating_add(1),
                        None => break,
                    }
                    continue;
                }
                let needed = size.saturating_sub(current.len());
                if from.saturating_add(needed) > n {
                    match current.pop() {
                        Some(last) => from = last.saturating_add(1),
                        None => break,
                    }
                    continue;
                }
                if !self.tick() {
                    return Ok(());
                }
                current.push(from);
                from = from.saturating_add(1);
                if self.known.conflicts(&current) {
                    current.pop();
                }
            }
        }
        Ok(())
    }

    fn names_of(&self, selection: &[usize]) -> Vec<String> {
        selection
            .iter()
            .filter_map(|c| self.names.get(*c).cloned())
            .collect()
    }

    /// `Some(true)` proven minimal, `Some(false)` possibly minimal, `None`
    /// known not minimal.
    fn classify_failing(&self, selection: &[usize]) -> Option<bool> {
        if selection.is_empty() {
            return Some(true);
        }
        // A large failure with a small budget has few known subsets.
        // Count only those, without allocating every one-change omission.
        let mut passed = 0usize;
        for (subset, outcome) in &self.records {
            if subset.len() < selection.len() && is_subset(subset, selection) {
                match outcome.status {
                    Status::Fail => return None,
                    Status::Pass => passed += 1,
                    Status::Conflict => {}
                }
            }
        }
        let required = u32::try_from(selection.len())
            .ok()
            .and_then(|n| 1usize.checked_shl(n));
        Some(required == passed.checked_add(1) && required.is_some())
    }

    fn finish(self) -> Diagnosis {
        let n = self.n();
        let counts = self.count();
        let complete = counts.untested == Some(0);
        let mut minimal_failing = Vec::new();
        let mut possible_minimal_failing = Vec::new();
        let mut largest_passing = Vec::new();
        let mut possible_largest_passing = Vec::new();
        let best = self
            .records
            .iter()
            .filter(|(_, o)| o.status == Status::Pass)
            .map(|(s, _)| s.len())
            .max();
        let proven = best.is_some_and(|size| {
            size == n
                || complete
                || counts
                    .by_size
                    .as_ref()
                    .is_some_and(|sizes| sizes.iter().skip(size + 1).all(|count| *count == 0))
        });
        for (selection, outcome) in &self.records {
            match outcome.status {
                Status::Fail => match self.classify_failing(selection) {
                    Some(true) => minimal_failing.push(selection.clone()),
                    Some(false) => possible_minimal_failing.push(selection.clone()),
                    None => {}
                },
                Status::Pass if Some(selection.len()) == best => {
                    if proven {
                        largest_passing.push(selection.clone());
                    } else {
                        possible_largest_passing.push(selection.clone());
                    }
                }
                _ => {}
            }
        }
        let notes = self.notes(&counts, complete);

        let mut records: Vec<(&Vec<usize>, &Outcome)> = self.records.iter().collect();
        records.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(b.0)));
        let all: Vec<usize> = (0..n).collect();
        Diagnosis {
            check: self.check.name().to_string(),
            changes: self.names.clone(),
            budget: self.budget,
            evaluated: self.records.len(),
            checks_run: self.checks_run,
            total: counts.total,
            conflicting: counts.conflicting,
            untested: counts.untested,
            untested_by_size: counts.by_size,
            complete,
            base: self.records.get(&Vec::new()).map(|o| o.status),
            full: self.records.get(&all).map(|o| o.status),
            conflicts: self.known_conflicts(),
            records: records
                .into_iter()
                .map(|(selection, outcome)| Record {
                    changes: self.names_of(selection),
                    status: outcome.status,
                    reason: outcome.reason.clone(),
                    conflicts: outcome.conflicts.clone(),
                    order: outcome.order,
                })
                .collect(),
            minimal_failing: self.sorted_names(minimal_failing),
            possible_minimal_failing: self.sorted_names(possible_minimal_failing),
            largest_passing: self.sorted_names(largest_passing),
            possible_largest_passing: self.sorted_names(possible_largest_passing),
            next: self.next.iter().map(|s| self.names_of(s)).collect(),
            notes,
        }
    }

    fn sorted_names(&self, mut selections: Vec<Vec<usize>>) -> Vec<Vec<String>> {
        selections.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        selections.iter().map(|s| self.names_of(s)).collect()
    }

    fn known_conflicts(&self) -> Vec<KnownConflict> {
        self.known
            .paths
            .iter()
            .filter(|(_, groups)| groups.len() >= 2)
            .map(|(path, groups)| {
                let kind = if groups.iter().any(|(edit, _)| edit.is_delete()) {
                    crate::ConflictKind::DeleteEdit
                } else if self.base.read(path).is_some() {
                    crate::ConflictKind::EditEdit
                } else {
                    crate::ConflictKind::AddAdd
                };
                let mut named: Vec<Vec<String>> = groups
                    .iter()
                    .map(|(_, members)| {
                        members
                            .iter()
                            .filter_map(|c| self.names.get(*c).cloned())
                            .collect()
                    })
                    .collect();
                named.sort();
                KnownConflict {
                    path: path.clone(),
                    kind: kind.to_string(),
                    groups: named,
                }
            })
            .collect()
    }

    fn count(&self) -> Counts {
        let n = self.n();
        let total = u32::try_from(n)
            .ok()
            .and_then(|n| 1u64.checked_shl(n))
            .filter(|_| n <= BITSET_LIMIT);
        let Some(total) = total else {
            return Counts::default();
        };
        // A count is useful only if it can be computed cheaply. Never
        // enumerate the power set just to describe an incomplete search.
        let mut work = self.budget.saturating_mul(64).clamp(1024, COUNT_WORK_LIMIT);
        let mut by_size = if self.known.is_empty() {
            (0..=n).map(|k| binomial(n, k)).collect::<Vec<_>>()
        } else if let Some(mut counts) =
            count_independent(total - 1, &self.known.neighbours, &mut work)
        {
            counts.resize(n + 1, 0);
            counts
        } else {
            return Counts {
                total: Some(total),
                ..Counts::default()
            };
        };
        let mut checked = 0;
        for (selection, outcome) in &self.records {
            // If we inferred conflicts, the graph already excluded these
            // selections. Otherwise count the observed conflicts once.
            if outcome.status != Status::Conflict {
                checked += 1;
            } else if !self.known.is_empty() {
                continue;
            }
            if let Some(slot) = by_size.get_mut(selection.len()) {
                *slot = slot.saturating_sub(1);
            }
        }
        let untested = by_size.iter().sum::<u64>();
        Counts {
            total: Some(total),
            conflicting: Some(total - untested - checked),
            untested: Some(untested),
            by_size: Some(by_size),
        }
    }

    fn notes(&self, counts: &Counts, complete: bool) -> Vec<String> {
        let mut notes = Vec::new();
        if self.n() == 0 {
            notes.push("no changes given: only the base selection exists".to_string());
        }
        if self.budget == 0 {
            notes.push("budget is zero: nothing was evaluated and nothing is known".to_string());
        }
        if self.base_fails() {
            notes.push(
                "the base fails the check on its own, so the empty selection is the only minimal failing selection; a change may still fix it"
                    .to_string(),
            );
        }
        let all: Vec<usize> = (0..self.n()).collect();
        if self.records.get(&all).map(|o| o.status) == Some(Status::Conflict) {
            notes.push(if self.infer_conflicts {
                format!("the full selection conflicts on {} path(s). Litze skips combinations known to conflict", self.known.paths.len())
            } else {
                "the full selection conflicts. With renames Litze checks each combination separately".to_string()
            });
        }
        if complete {
            notes.push(
                "complete: every selection was evaluated or is a known conflict, so minimal_failing and largest_passing are exhaustive"
                    .to_string(),
            );
        } else {
            let untested = counts
                .untested
                .map_or_else(|| "too many to count".to_string(), |u| u.to_string());
            notes.push(format!(
                "incomplete: untested selections: {untested}; minimal_failing and largest_passing list only proven results, and other selections may fail or pass"
            ));
        }
        if self.idle_limit_hit {
            notes.push(
                "the search stopped after too many steps without a new selection to evaluate"
                    .to_string(),
            );
        }
        notes
    }
}

#[derive(Default)]
struct Counts {
    total: Option<u64>,
    conflicting: Option<u64>,
    untested: Option<u64>,
    by_size: Option<Vec<u64>>,
}

fn bit(change: usize) -> u64 {
    u32::try_from(change)
        .ok()
        .and_then(|c| 1u64.checked_shl(c))
        .unwrap_or(0)
}

fn mask(selection: &[usize]) -> u64 {
    selection.iter().fold(0, |acc, c| acc | bit(*c))
}

fn bits(mut set: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if set == 0 {
            return None;
        }
        let index = set.trailing_zeros() as usize;
        set &= set - 1;
        Some(index)
    })
}

fn conflicting(selection: u64, adj: &[u64]) -> bool {
    bits(selection).any(|c| adj.get(c).is_some_and(|a| a & selection != 0))
}

/// Entry k counts conflict-free selections of size k. All coefficients
/// fit in u64 because we count subsets of at most 63 changes.
fn count_independent(remaining: u64, adj: &[u64], work: &mut usize) -> Option<Vec<u64>> {
    *work = work.checked_sub(1)?;
    let neighbours = |c: usize| adj.get(c).copied().unwrap_or(0) & remaining;
    let linked = bits(remaining)
        .filter(|c| neighbours(*c) != 0)
        .fold(0u64, |acc, c| acc | bit(c));
    if linked == 0 {
        let n = remaining.count_ones() as usize;
        return Some((0..=n).map(|k| binomial(n, k)).collect());
    }
    // Disconnected components can be chosen independently. Combine
    // their counts by adding the sizes, without listing the selections.
    let mut component = linked & linked.wrapping_neg();
    loop {
        let grown = bits(component).fold(component, |acc, c| acc | neighbours(c));
        if grown == component {
            break;
        }
        component = grown;
    }
    if component != remaining {
        let left = count_independent(component, adj, work)?;
        let right = count_independent(remaining & !component, adj, work)?;
        let mut counts = vec![0; left.len() + right.len() - 1];
        for (i, a) in left.iter().enumerate() {
            for (j, b) in right.iter().enumerate() {
                *counts.get_mut(i + j)? += a * b;
            }
        }
        return Some(counts);
    }
    // Excluding the pivot leaves its neighbours eligible. Including it
    // excludes all of them and increases the selection size by one.
    let pivot = bits(component).max_by_key(|c| (neighbours(*c).count_ones(), *c))?;
    let rest = component & !bit(pivot);
    let mut counts = count_independent(rest, adj, work)?;
    let with = count_independent(rest & !neighbours(pivot), adj, work)?;
    counts.resize(counts.len().max(with.len() + 1), 0);
    for (count, add) in counts.iter_mut().skip(1).zip(with) {
        *count += add;
    }
    Some(counts)
}

fn binomial(n: usize, k: usize) -> u64 {
    let k = k.min(n.saturating_sub(k));
    let mut result: u128 = 1;
    for i in 0..k {
        let top = u128::try_from(n.saturating_sub(i)).unwrap_or(u128::MAX);
        let bottom = u128::try_from(i.saturating_add(1)).unwrap_or(1);
        result = result.saturating_mul(top) / bottom;
    }
    u64::try_from(result).unwrap_or(u64::MAX)
}

fn is_subset(small: &[usize], large: &[usize]) -> bool {
    small.iter().all(|c| large.binary_search(c).is_ok())
}

fn with(selection: &[usize], change: usize) -> Vec<usize> {
    let mut out = selection.to_vec();
    if let Err(position) = out.binary_search(&change) {
        out.insert(position, change);
    }
    out
}

/// Splits a sorted selection into `parts` contiguous, non-empty chunks.
fn split(selection: &[usize], parts: usize) -> Vec<Vec<usize>> {
    let len = selection.len();
    let parts = parts.clamp(1, len.max(1));
    (0..parts)
        .map(|i| {
            let start = i.saturating_mul(len) / parts;
            let end = i.saturating_add(1).saturating_mul(len) / parts;
            selection
                .get(start..end)
                .map(<[usize]>::to_vec)
                .unwrap_or_default()
        })
        .filter(|chunk| !chunk.is_empty())
        .collect()
}

/// Every proper subset of a selection of at most [`MAX_PROOF_SIZE`] changes,
/// by ascending size, then by position.
fn proper_subsets(selection: &[usize]) -> Vec<Vec<usize>> {
    let len = selection.len().min(MAX_PROOF_SIZE);
    let full = (1u32 << len).saturating_sub(1);
    let mut masks: Vec<u32> = (0..full).collect();
    masks.sort_by_key(|m| (m.count_ones(), std::cmp::Reverse(m.reverse_bits())));
    masks
        .into_iter()
        .map(|m| {
            selection
                .iter()
                .enumerate()
                .filter(|(i, _)| u32::try_from(*i).is_ok_and(|i| m & (1 << i) != 0))
                .map(|(_, c)| *c)
                .collect()
        })
        .collect()
}
