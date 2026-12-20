//! The fixture, an independent model of durable acknowledgements and a
//! harness that drives real [`Store`]s over a simulated [`World`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use litze::{
    CandidateId, Change, Check, ComposeError, DecisionId, EvidenceId, Resolution, RevisionId,
    Snapshot, TreeId, View, compose, compose_with,
};
use litze_store::{Index, Release, Store};

use super::world::{Fault, Reboot, STAGE_PREFIX, Shared, Sim, World};

/// A publication request: selected changes, decisions and checks.
pub struct Plan {
    revisions: Vec<usize>,
    decisions: Vec<usize>,
    checks: Vec<usize>,
    /// Plans with equal inputs share one candidate and one release slot.
    group: usize,
}

/// What a valid release for a plan must contain.
#[derive(Debug)]
pub struct Expected {
    pub candidate: CandidateId,
    pub tree: TreeId,
    pub evidence: EvidenceId,
    pub passed: bool,
    pub revisions: Vec<RevisionId>,
    pub decisions: Vec<DecisionId>,
    pub checks: Vec<String>,
}

/// One base, three drafts (two of them conflicting), both decisions on the
/// conflict and a handful of publications.
pub struct Universe {
    pub base: Snapshot,
    pub changes: Vec<Change>,
    pub decisions: Vec<Resolution>,
    checks: Vec<Check>,
    pub plans: Vec<Plan>,
    pub expected: Vec<Expected>,
}

impl Universe {
    /// Plan that publishes agent-a's draft with agent-b's after the reviewer chose agent-a.
    pub const CHOSE_A: usize = 2;
    /// Same candidate as [`Self::CHOSE_A`], other evidence.
    pub const CHOSE_A_OTHER_EVIDENCE: usize = 6;

    pub fn new() -> Self {
        let base = Snapshot::new([("config", "base"), ("notes", "base")]);
        let draft = |name: &str, path: &str, text: &str| {
            let mut workspace = base.fork(name);
            workspace.write(path, text);
            workspace.change()
        };
        let changes = vec![
            draft("agent-a", "config", "from a"),
            draft("agent-b", "config", "from b"),
            draft("agent-c", "notes", "from c"),
        ];
        let conflict = match compose(&base, &changes[..2]) {
            Err(ComposeError::Conflicts(found)) => found.into_iter().next(),
            _ => None,
        }
        .expect("agent-a and agent-b conflict");
        let decisions = vec![
            conflict.choose("agent-a").expect("agent-a takes part"),
            conflict.choose("agent-b").expect("agent-b takes part"),
        ];
        let checks = vec![
            Check::new("readable", |view: &dyn View| {
                view.read("config")
                    .map(|_| ())
                    .ok_or_else(|| "no config".into())
            }),
            Check::new("notes-present", |view: &dyn View| {
                view.read("notes")
                    .map(|_| ())
                    .ok_or_else(|| "no notes".into())
            }),
            Check::new("not-a-alone", |view: &dyn View| {
                if view.read_str("config") == Some("from a")
                    && view.read_str("notes") == Some("base")
                {
                    Err("agent-a needs a review".into())
                } else {
                    Ok(())
                }
            }),
        ];
        let plan = |revisions: &[usize], decisions: &[usize], checks: &[usize], group| Plan {
            revisions: revisions.to_vec(),
            decisions: decisions.to_vec(),
            checks: checks.to_vec(),
            group,
        };
        let plans = vec![
            plan(&[2], &[], &[0], 0),
            plan(&[0, 2], &[], &[0, 2], 1),
            plan(&[0, 1], &[0], &[0], 2),
            plan(&[0, 1], &[1], &[0], 3),
            plan(&[0], &[], &[0, 2], 4),
            plan(&[2], &[], &[0, 1], 0),
            plan(&[0, 1], &[0], &[0, 1], 2),
        ];
        let mut universe = Self {
            base,
            changes,
            decisions,
            checks,
            plans,
            expected: Vec::new(),
        };
        universe.expected = (0..universe.plans.len())
            .map(|plan| universe.expect_release(plan))
            .collect();
        universe
    }

    fn selection(&self, plan: usize) -> (Vec<Change>, Vec<Resolution>, Vec<&Check>) {
        let plan = &self.plans[plan];
        (
            plan.revisions
                .iter()
                .map(|&i| self.changes[i].clone())
                .collect(),
            plan.decisions
                .iter()
                .map(|&i| self.decisions[i].clone())
                .collect(),
            plan.checks.iter().map(|&i| &self.checks[i]).collect(),
        )
    }

    fn expect_release(&self, plan: usize) -> Expected {
        let (changes, resolutions, checks) = self.selection(plan);
        let candidate = compose_with(&self.base, &changes, &resolutions).expect("plans compose");
        let checked = candidate.check(&checks);
        let mut revisions: Vec<_> = changes.iter().map(Change::revision_id).collect();
        revisions.sort_unstable();
        let mut decisions: Vec<_> = resolutions.iter().map(Resolution::id).collect();
        decisions.sort_unstable();
        Expected {
            candidate: candidate.id(),
            tree: candidate.materialize().tree_id(),
            evidence: checked.evidence_id(),
            passed: checked.verdict().passed(),
            revisions,
            decisions,
            checks: checked
                .verdict()
                .outcomes
                .iter()
                .filter(|outcome| outcome.result.is_ok())
                .map(|outcome| outcome.check.clone())
                .collect(),
        }
    }

    /// Every action the sequences choose from.
    pub fn actions(&self) -> Vec<Action> {
        let mut all = vec![Action::Snapshot];
        all.extend((0..self.changes.len()).map(Action::Revision));
        all.extend((0..self.decisions.len()).map(Action::Decision));
        all.extend((0..self.plans.len()).map(Action::Publish));
        all
    }

    fn revision_index(&self, id: RevisionId) -> Option<usize> {
        self.changes.iter().position(|c| c.revision_id() == id)
    }

    /// The record an action writes and the variant (plan) it writes.
    fn target(&self, action: Action) -> (Rec, usize) {
        match action {
            Action::Snapshot => (Rec::Tree, 0),
            Action::Revision(i) => (Rec::Revision(i), 0),
            Action::Decision(i) => (Rec::Decision(i), 0),
            Action::Publish(p) => (Rec::Release(self.plans[p].group), p),
        }
    }

    /// Records that must exist before `rec` (variant `plan`) may exist.
    fn deps(&self, rec: Rec, plan: usize) -> BTreeSet<Rec> {
        let mut deps = BTreeSet::new();
        match rec {
            Rec::Tree => {}
            Rec::Revision(_) => {
                deps.insert(Rec::Tree);
            }
            Rec::Decision(i) => {
                deps.insert(Rec::Tree);
                deps.extend(
                    self.decisions[i]
                        .participants()
                        .iter()
                        .filter_map(|&id| self.revision_index(id))
                        .map(Rec::Revision),
                );
            }
            Rec::Release(_) => {
                let plan = &self.plans[plan];
                deps.insert(Rec::Tree);
                deps.extend(plan.revisions.iter().map(|&i| Rec::Revision(i)));
                for &d in &plan.decisions {
                    deps.insert(Rec::Decision(d));
                    deps.extend(self.deps(Rec::Decision(d), 0));
                }
            }
        }
        deps
    }
}

/// A store operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Snapshot,
    Revision(usize),
    Decision(usize),
    Publish(usize),
}

/// A record kind and index in the fixture. Releases are indexed by plan group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rec {
    Tree,
    Revision(usize),
    Decision(usize),
    Release(usize),
}

/// What the model knows about a record.
#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    /// Known not to exist.
    Absent,
    /// May exist, written by one of these plans (0 for non-releases).
    Maybe(BTreeSet<usize>),
    /// Acknowledged or recovered after reboot. Must survive every later crash.
    Acked(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expect {
    Success,
    Failure,
    Either,
}

/// Durable acknowledgements, kept without looking at the store.
#[derive(Default)]
struct Model {
    states: BTreeMap<Rec, State>,
}

impl Model {
    fn state(&self, rec: Rec) -> State {
        self.states.get(&rec).cloned().unwrap_or(State::Absent)
    }

    fn expect(&self, universe: &Universe, action: Action) -> Expect {
        let (rec, plan) = universe.target(action);
        if let Action::Publish(p) = action {
            if !universe.expected[p].passed {
                return Expect::Failure;
            }
        }
        let deps = universe.deps(rec, plan);
        if deps.iter().any(|&dep| self.state(dep) == State::Absent) {
            return Expect::Failure;
        }
        let deps_acked = deps
            .iter()
            .all(|&dep| matches!(self.state(dep), State::Acked(_)));
        match self.state(rec) {
            State::Acked(other) if other != plan => Expect::Failure,
            State::Maybe(plans) if plans.iter().any(|&other| other != plan) => Expect::Either,
            _ if deps_acked => Expect::Success,
            _ => Expect::Either,
        }
    }

    fn record(&mut self, universe: &Universe, action: Action, succeeded: bool, faulted: bool) {
        let (rec, plan) = universe.target(action);
        if succeeded {
            for dep in universe.deps(rec, plan) {
                if let State::Maybe(_) | State::Absent = self.state(dep) {
                    self.states.insert(dep, State::Acked(0));
                }
            }
            self.states.insert(rec, State::Acked(plan));
        } else if faulted {
            let next = match self.state(rec) {
                State::Absent => State::Maybe(BTreeSet::from([plan])),
                State::Maybe(mut plans) => {
                    plans.insert(plan);
                    State::Maybe(plans)
                }
                acked @ State::Acked(_) => acked,
            };
            self.states.insert(rec, next);
        }
    }
}

/// A failed property, with enough context to replay it.
#[derive(Debug)]
pub struct Violation(pub String);

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn violation<T>(message: impl Into<String>) -> Result<T, Violation> {
    Err(Violation(message.into()))
}

/// Several writers on one simulated machine, checked against the model.
pub struct Harness<'u> {
    universe: &'u Universe,
    pub world: Shared,
    pub stores: Vec<Store<Sim>>,
    model: Model,
    pub trace: Vec<String>,
    /// Backend calls made by the last action, excluding checks.
    pub last_calls: Vec<String>,
    /// The fault that fired during the last action.
    pub last_fired: Option<Fault>,
}

impl<'u> Harness<'u> {
    pub fn new(universe: &'u Universe) -> Self {
        let world = World::shared();
        let stores = (0..2).map(|_| Store::new(Sim::open(&world))).collect();
        Self {
            universe,
            world,
            stores,
            model: Model::default(),
            trace: Vec::new(),
            last_calls: Vec::new(),
            last_fired: None,
        }
    }

    /// Run `actions` without faults; each must succeed.
    pub fn prepared(universe: &'u Universe, actions: &[Action]) -> Result<Self, Violation> {
        let mut harness = Self::new(universe);
        for &action in actions {
            if !harness.act(0, action, None, Reboot::Lose)? {
                return violation(format!("setup action {action:?} failed"));
            }
        }
        Ok(harness)
    }

    /// Whether the model says `action` must be refused now.
    pub fn must_refuse(&self, action: Action) -> bool {
        self.model.expect(self.universe, action) == Expect::Failure
    }

    /// The trace so far, one event per line.
    pub fn report(&self, headline: &str) -> String {
        format!("{headline}\ntrace:\n  {}", self.trace.join("\n  "))
    }

    fn drain(&mut self) {
        let log = self.world.borrow_mut().drain_log();
        self.trace
            .extend(log.into_iter().map(|line| format!("  {line}")));
    }

    /// Run `action` on writer `agent`, optionally with `fault` armed
    /// `offset` calls ahead. A crash reboots with `reboot`. Returns whether
    /// the store acknowledged the action.
    pub fn act(
        &mut self,
        agent: usize,
        action: Action,
        fault: Option<(usize, Fault)>,
        reboot: Reboot,
    ) -> Result<bool, Violation> {
        let expect = self.model.expect(self.universe, action);
        if let Some((offset, fault)) = fault {
            self.world.borrow_mut().arm(offset, fault);
        }
        let before = self.world.borrow().ops();
        let result = run(self.universe, &mut self.stores[agent], action);
        let fired = self.world.borrow_mut().take_fired();
        self.last_calls = self.world.borrow().calls[before..].to_vec();
        self.last_fired = fired;
        self.drain();
        let shown = match &result {
            Ok(_) => "acknowledged".to_owned(),
            Err(error) => format!("refused: {error}"),
        };
        self.trace.push(format!(
            "writer {agent} {action:?} (armed {fault:?}, fired {fired:?}, model {expect:?}) -> {shown}"
        ));
        match (&result, expect) {
            (Ok(outcome), Expect::Failure) => {
                return violation(format!(
                    "{action:?} succeeded with {outcome:?}, model forbids it"
                ));
            }
            (Err(error), Expect::Success) if fired.is_none() => {
                return violation(format!("{action:?} refused without a fault: {error}"));
            }
            (Ok(outcome), _) => self.check_outcome(action, outcome)?,
            _ => {}
        }
        let succeeded = result.is_ok();
        // An interrupted dependency read cannot have created our record.
        let attempted_install = self
            .last_calls
            .iter()
            .any(|call| call.starts_with("install("));
        self.model.record(
            self.universe,
            action,
            succeeded,
            fired.is_some() && attempted_install,
        );
        if self.world.borrow().is_down() {
            self.crash(reboot)?;
        } else {
            self.compare(false)?;
        }
        Ok(succeeded)
    }

    /// Crash the machine, reopen every writer and compare with the model.
    pub fn crash(&mut self, mode: Reboot) -> Result<(), Violation> {
        self.world.borrow_mut().reboot(mode);
        self.drain();
        self.stores = (0..self.stores.len())
            .map(|_| Store::new(Sim::open(&self.world)))
            .collect();
        self.compare(true)
    }

    fn check_outcome(&self, action: Action, outcome: &Outcome) -> Result<(), Violation> {
        let u = self.universe;
        let fine = match (action, outcome) {
            (Action::Snapshot, Outcome::Tree(id)) => *id == u.base.tree_id(),
            (Action::Revision(i), Outcome::Revision(id)) => *id == u.changes[i].revision_id(),
            (Action::Decision(i), Outcome::Decision(id)) => *id == u.decisions[i].id(),
            (Action::Publish(p), Outcome::Release(release)) => {
                release_matches(u, release, &u.expected[p])
            }
            _ => false,
        };
        if fine {
            Ok(())
        } else {
            violation(format!("{action:?} returned {outcome:?}"))
        }
    }

    /// Compare what the store can rebuild with the model.
    fn compare(&mut self, rebooted: bool) -> Result<(), Violation> {
        let u = self.universe;
        let names = self.world.borrow().records();
        for name in &names {
            if !well_formed(name) {
                return violation(format!("unexpected directory entry {name}"));
            }
        }
        let store = &self.stores[0];
        let index = store
            .rebuild()
            .or_else(|error| violation(format!("rebuild failed: {error}")))?;
        let present = present(u, store, &index)?;
        if index_len(&index) != names.len() {
            return violation(format!(
                "index lists {} records, directory holds {}",
                index_len(&index),
                names.len()
            ));
        }
        for (&rec, &plan) in &present {
            for dep in u.deps(rec, plan) {
                if !present.contains_key(&dep) {
                    return violation(format!("{rec:?} is present without its dependency {dep:?}"));
                }
            }
            let allowed = match self.model.state(rec) {
                State::Absent => false,
                State::Maybe(plans) => plans.contains(&plan),
                State::Acked(acked) => acked == plan,
            };
            if !allowed {
                return violation(format!(
                    "{rec:?} (plan {plan}) is present, model has {:?}",
                    self.model.state(rec)
                ));
            }
        }
        let snapshot: Vec<(Rec, State)> = self
            .model
            .states
            .iter()
            .map(|(&rec, state)| (rec, state.clone()))
            .collect();
        for (rec, state) in snapshot {
            match (state, present.get(&rec)) {
                (State::Acked(_), None) => {
                    return violation(format!("acknowledged {rec:?} was lost"));
                }
                (State::Maybe(_), Some(&plan)) if rebooted => {
                    self.model.states.insert(rec, State::Acked(plan));
                }
                (State::Maybe(_), None) if rebooted => {
                    self.model.states.insert(rec, State::Absent);
                }
                _ => {}
            }
        }
        self.trace.push(format!(
            "  compare{}: {} records, {} stages",
            if rebooted { " after reboot" } else { "" },
            names.len(),
            self.world.borrow().names().len() - names.len()
        ));
        Ok(())
    }
}

/// What a successful action returned.
#[derive(Debug)]
pub enum Outcome {
    Tree(TreeId),
    Revision(RevisionId),
    Decision(DecisionId),
    Release(Release),
}

fn run(universe: &Universe, store: &mut Store<Sim>, action: Action) -> Result<Outcome, String> {
    let shown = |error: litze_store::Error| error.to_string();
    match action {
        Action::Snapshot => store
            .put_snapshot(&universe.base)
            .map(Outcome::Tree)
            .map_err(shown),
        Action::Revision(i) => store
            .put_revision(&universe.changes[i])
            .map(Outcome::Revision)
            .map_err(shown),
        Action::Decision(i) => store
            .put_decision(&universe.decisions[i])
            .map(Outcome::Decision)
            .map_err(shown),
        Action::Publish(p) => {
            let (changes, resolutions, checks) = universe.selection(p);
            let candidate = compose_with(&universe.base, &changes, &resolutions)
                .map_err(|error| format!("fixture does not compose: {error}"))?;
            let checked = candidate.check(&checks);
            let expected = &universe.expected[p];
            store
                .publish(
                    &checked,
                    universe.base.tree_id(),
                    &expected.revisions,
                    &expected.decisions,
                )
                .map(Outcome::Release)
                .map_err(shown)
        }
    }
}

/// Whether `release` carries exactly the expected fields.
pub fn release_matches(universe: &Universe, release: &Release, expected: &Expected) -> bool {
    let mut revisions = release.revisions.clone();
    revisions.sort_unstable();
    let mut decisions = release.decisions.clone();
    decisions.sort_unstable();
    release.candidate == expected.candidate
        && release.tree == expected.tree
        && release.evidence == expected.evidence
        && release.base == universe.base.tree_id()
        && revisions == expected.revisions
        && decisions == expected.decisions
        && release.checks == expected.checks
}

fn well_formed(name: &str) -> bool {
    let Some((kind, hex)) = name.split_once('-') else {
        return false;
    };
    matches!(kind, "tree" | "revision" | "decision" | "release")
        && hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && !name.starts_with(STAGE_PREFIX)
}

fn index_len(index: &Index) -> usize {
    index.snapshots.len() + index.revisions.len() + index.decisions.len() + index.releases.len()
}

fn sorted_unique<T: Ord + fmt::Debug>(what: &str, items: &[T]) -> Result<(), Violation> {
    if items.windows(2).all(|pair| pair[0] < pair[1]) {
        Ok(())
    } else {
        violation(format!("index {what} not sorted and unique: {items:?}"))
    }
}

/// Map every indexed record to the fixture and read it back in full.
fn present(
    u: &Universe,
    store: &Store<Sim>,
    index: &Index,
) -> Result<BTreeMap<Rec, usize>, Violation> {
    sorted_unique("snapshots", &index.snapshots)?;
    sorted_unique("revisions", &index.revisions)?;
    sorted_unique("decisions", &index.decisions)?;
    sorted_unique("releases", &index.releases)?;
    let read_failed =
        |what: String| move |error: litze_store::Error| Violation(format!("{what}: {error}"));
    let mut found = BTreeMap::new();
    for &id in &index.snapshots {
        let snapshot = store
            .snapshot(id)
            .map_err(read_failed(format!("snapshot {id}")))?;
        if id != u.base.tree_id() || snapshot != u.base {
            return violation(format!("phantom snapshot {id}"));
        }
        found.insert(Rec::Tree, 0);
    }
    for &id in &index.revisions {
        let change = store
            .revision(id)
            .map_err(read_failed(format!("revision {id}")))?;
        let Some(i) = u.revision_index(id).filter(|&i| u.changes[i] == change) else {
            return violation(format!("phantom revision {id}"));
        };
        found.insert(Rec::Revision(i), 0);
    }
    for &id in &index.decisions {
        let decision = store
            .decision(id)
            .map_err(read_failed(format!("decision {id}")))?;
        let Some(i) = u
            .decisions
            .iter()
            .position(|d| *d == decision && d.id() == id)
        else {
            return violation(format!("phantom decision {id}"));
        };
        found.insert(Rec::Decision(i), 0);
    }
    for &id in &index.releases {
        let release = store
            .release(id)
            .map_err(read_failed(format!("release {id}")))?;
        let Some(plan) = (0..u.plans.len()).find(|&p| release_matches(u, &release, &u.expected[p]))
        else {
            return violation(format!("release {id} matches no plan: {release:?}"));
        };
        if !u.expected[plan].passed {
            return violation(format!("release {id} stored failing evidence"));
        }
        found.insert(Rec::Release(u.plans[plan].group), plan);
    }
    Ok(found)
}
