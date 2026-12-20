//! An independent, seeded model of drafts, holds, decisions, releases,
//! restarts, interrupted sweeps and collection, checked step by step
//! against the real store on disk.
//!
//! The model never asks the store what to expect. It tracks which drafts
//! exist and why each one must stay, and derives every classification
//! itself. Only byte counts are read from the directory, because record
//! encodings are the store's business.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use litze::{BlobId, Change, ComposeError, DecisionId, RevisionId, Snapshot, compose};
use litze_store::{Collection, Disk, Store, collect};

use crate::fixture::{
    draft, fresh, listing, open, owner, pass, record_len, revision_name, revision_path, sorted,
    unknown, would_block,
};

const PATHS: [&str; 3] = ["a.txt", "b.txt", "c.txt"];
const OWNERS: [&str; 3] = ["workspace-a", "workspace-b", "workspace-c"];

/// A deterministic `SplitMix64` generator.
struct Rng(u64);

impl Rng {
    const fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A value in `0..bound`; `bound` must be positive.
    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        (!items.is_empty()).then(|| &items[self.below(items.len())])
    }
}

struct Draft {
    change: Change,
    base: usize,
    path: usize,
}

struct Model {
    seed: u64,
    step: usize,
    dir: PathBuf,
    rng: Rng,
    bases: Vec<Snapshot>,
    drafts: Vec<Draft>,
    owners: Vec<BlobId>,
    present: BTreeSet<RevisionId>,
    decisions: BTreeMap<DecisionId, Vec<RevisionId>>,
    releases: BTreeMap<litze::CandidateId, Vec<RevisionId>>,
    pins: BTreeSet<(usize, RevisionId)>,
    store: Option<Store<Disk>>,
    trace: Vec<String>,
    coverage: Coverage,
}

/// How often each interesting outcome occurred, so a passing run proves
/// that the paths it claims to test actually ran.
#[derive(Debug, Default)]
pub struct Coverage {
    pub collected: usize,
    pub held: usize,
    pub decided: usize,
    pub released: usize,
    pub absent: usize,
    pub blocked: usize,
    pub interrupted: usize,
    pub refused_holds: usize,
    pub reput: usize,
}

impl Coverage {
    pub fn add(&mut self, other: &Self) {
        self.collected += other.collected;
        self.held += other.held;
        self.decided += other.decided;
        self.released += other.released;
        self.absent += other.absent;
        self.blocked += other.blocked;
        self.interrupted += other.interrupted;
        self.refused_holds += other.refused_holds;
        self.reput += other.reput;
    }

    /// Every counted outcome happened at least once.
    pub fn complete(&self) -> bool {
        [
            self.collected,
            self.held,
            self.decided,
            self.released,
            self.absent,
            self.blocked,
            self.interrupted,
            self.refused_holds,
            self.reput,
        ]
        .iter()
        .all(|&count| count > 0)
    }
}

/// Runs one seeded sequence and checks every step.
pub fn run(seed: u64, steps: usize) -> Coverage {
    let mut model = Model::new(seed);
    for step in 0..steps {
        model.step = step;
        model.act();
    }
    model.collect_and_check(true);
    model.check_store();
    drop(model.store.take());
    fs::remove_dir_all(&model.dir).unwrap();
    model.coverage
}

impl Model {
    fn new(seed: u64) -> Self {
        let dir = fresh(&format!("model-{seed}"));
        let bases = vec![
            Snapshot::new(PATHS.map(|path| (path, "base one\n"))),
            Snapshot::new(PATHS.map(|path| (path, "base two\n"))),
        ];
        let mut store = open(&dir);
        for base in &bases {
            store.put_snapshot(base).unwrap();
        }
        Self {
            seed,
            step: 0,
            dir,
            rng: Rng(seed),
            bases,
            drafts: Vec::new(),
            owners: OWNERS.iter().map(|label| owner(label)).collect(),
            present: BTreeSet::new(),
            decisions: BTreeMap::new(),
            releases: BTreeMap::new(),
            pins: BTreeSet::new(),
            store: Some(store),
            trace: Vec::new(),
            coverage: Coverage::default(),
        }
    }

    fn context(&self) -> String {
        format!(
            "seed {} step {}; replay with LITZE_GC_SEED={}\n{}",
            self.seed,
            self.step,
            self.seed,
            self.trace.join("\n")
        )
    }

    fn note(&mut self, line: String) {
        if std::env::var_os("LITZE_GC_TRACE").is_some() {
            println!("seed {} step {}: {line}", self.seed, self.step);
        }
        self.trace.push(line);
    }

    fn store(&mut self) -> &mut Store<Disk> {
        let dir = self.dir.clone();
        self.store.get_or_insert_with(|| open(&dir))
    }

    fn act(&mut self) {
        match self.rng.below(100) {
            0..=24 => self.new_draft(),
            25..=29 => self.reput(),
            30..=39 => self.decide(),
            40..=47 => self.release(),
            48..=59 => self.pin(),
            60..=67 => self.unpin(),
            68..=73 => self.restart(),
            74..=78 => self.interrupt(),
            79..=82 => self.blocked(),
            _ => {
                let apply = self.rng.chance(60);
                self.collect_and_check(apply);
            }
        }
    }

    fn new_draft(&mut self) {
        let base = self.rng.below(self.bases.len());
        let path = self.rng.below(PATHS.len());
        let n = self.drafts.len();
        let change = draft(
            &self.bases[base],
            &format!("w{n}"),
            PATHS[path],
            &format!("seed {} draft {n}\n", self.seed),
        );
        let id = self.store().put_revision(&change).unwrap();
        assert_eq!(id, change.revision_id());
        self.note(format!(
            "draft {n} {} base {base} {}",
            id.short(),
            PATHS[path]
        ));
        self.present.insert(id);
        self.drafts.push(Draft { change, base, path });
    }

    /// Stores a collected draft again, as sync from another store would.
    fn reput(&mut self) {
        let gone: Vec<usize> = (0..self.drafts.len())
            .filter(|&n| !self.present.contains(&self.drafts[n].change.revision_id()))
            .collect();
        let Some(&n) = self.rng.pick(&gone) else {
            return;
        };
        let change = self.drafts[n].change.clone();
        let id = self.store().put_revision(&change).unwrap();
        self.note(format!("reput {n} {}", id.short()));
        self.coverage.reput += 1;
        self.present.insert(id);
    }

    fn present_drafts(&self) -> Vec<usize> {
        (0..self.drafts.len())
            .filter(|&n| self.present.contains(&self.drafts[n].change.revision_id()))
            .collect()
    }

    fn decide(&mut self) {
        let present = self.present_drafts();
        let mut pairs = Vec::new();
        for (i, &x) in present.iter().enumerate() {
            for &y in &present[i + 1..] {
                let (a, b) = (&self.drafts[x], &self.drafts[y]);
                if a.base == b.base && a.path == b.path {
                    pairs.push((x, y));
                }
            }
        }
        let Some(&(x, y)) = self.rng.pick(&pairs) else {
            return;
        };
        let base = &self.bases[self.drafts[x].base];
        let changes = [self.drafts[x].change.clone(), self.drafts[y].change.clone()];
        let Err(ComposeError::Conflicts(conflicts)) = compose(base, &changes) else {
            panic!("drafts {x} and {y} must conflict\n{}", self.context());
        };
        let side = if self.rng.chance(50) { x } else { y };
        let decision = conflicts[0].choose(&format!("w{side}")).unwrap();
        let id = self.store().put_decision(&decision).unwrap();
        self.note(format!("decide {x} vs {y} for {side}: {}", id.short()));
        self.decisions.insert(id, decision.participants().to_vec());
    }

    fn release(&mut self) {
        let base = self.rng.below(self.bases.len());
        let mut chosen: Vec<usize> = Vec::new();
        let mut candidates: Vec<usize> = self
            .present_drafts()
            .into_iter()
            .filter(|&n| self.drafts[n].base == base)
            .collect();
        let want = 1 + self.rng.below(PATHS.len());
        while chosen.len() < want && !candidates.is_empty() {
            let n = candidates.swap_remove(self.rng.below(candidates.len()));
            if chosen
                .iter()
                .all(|&c| self.drafts[c].path != self.drafts[n].path)
            {
                chosen.push(n);
            }
        }
        if chosen.is_empty() {
            return;
        }
        let changes: Vec<Change> = chosen
            .iter()
            .map(|&n| self.drafts[n].change.clone())
            .collect();
        let snapshot = self.bases[base].clone();
        let candidate = compose(&snapshot, &changes).unwrap();
        let check = pass();
        let checked = candidate.check(&[&check]);
        let ids = sorted(changes.iter().map(Change::revision_id));
        let tree = snapshot.tree_id();
        let release = self.store().publish(&checked, tree, &ids, &[]).unwrap();
        self.note(format!(
            "release {} of {chosen:?}",
            release.candidate.short()
        ));
        self.releases.insert(release.candidate, ids);
    }

    fn pin(&mut self) {
        if self.drafts.is_empty() {
            return;
        }
        let who = self.rng.below(self.owners.len());
        let n = self.rng.below(self.drafts.len());
        let id = self.drafts[n].change.revision_id();
        let holder = self.owners[who];
        let result = self.store().pin_revision(holder, id);
        let present = self.present.contains(&id);
        self.note(format!("pin {who} {n} present={present}: {result:?}"));
        if present {
            assert!(result.is_ok(), "pin failed: {result:?}\n{}", self.context());
            self.pins.insert((who, id));
        } else {
            assert!(
                result.is_err(),
                "pinned a missing draft\n{}",
                self.context()
            );
            assert!(!self.dir.join(crate::fixture::pin_name(holder, id)).exists());
            self.coverage.refused_holds += 1;
        }
    }

    fn unpin(&mut self) {
        let pinned: Vec<(usize, RevisionId)> = self.pins.iter().copied().collect();
        let (who, id) = match self.rng.pick(&pinned) {
            Some(&pin) if self.rng.chance(80) => pin,
            _ if !self.drafts.is_empty() => {
                let n = self.rng.below(self.drafts.len());
                (
                    self.rng.below(self.owners.len()),
                    self.drafts[n].change.revision_id(),
                )
            }
            _ => return,
        };
        let holder = self.owners[who];
        self.store().unpin_revision(holder, id).unwrap();
        // A retry of a release that already happened is harmless.
        if self.rng.chance(30) {
            self.store().unpin_revision(holder, id).unwrap();
        }
        self.note(format!("unpin {who} {}", id.short()));
        self.pins.remove(&(who, id));
    }

    fn restart(&mut self) {
        self.note("restart".to_string());
        drop(self.store.take());
    }

    /// Counts each reason that keeps `id`, when it is the only reason.
    fn count_protection(&mut self, id: RevisionId) {
        let held = self.pins.iter().any(|&(_, pinned)| pinned == id);
        let decided = self.decisions.values().any(|ids| ids.contains(&id));
        let released = self.releases.values().any(|ids| ids.contains(&id));
        match (held, decided, released) {
            (true, false, false) => self.coverage.held += 1,
            (false, true, false) => self.coverage.decided += 1,
            (false, false, true) => self.coverage.released += 1,
            _ => {}
        }
    }

    fn protected(&self, id: RevisionId) -> bool {
        self.pins.iter().any(|&(_, pinned)| pinned == id)
            || self.decisions.values().any(|ids| ids.contains(&id))
            || self.releases.values().any(|ids| ids.contains(&id))
    }

    /// Leaves an arbitrary subset of collectable drafts missing, as a
    /// sweep interrupted by a crash may.
    fn interrupt(&mut self) {
        drop(self.store.take());
        let collectable: Vec<RevisionId> = self
            .present
            .iter()
            .copied()
            .filter(|&id| !self.protected(id))
            .collect();
        for id in collectable {
            if self.rng.chance(50) {
                fs::remove_file(revision_path(&self.dir, id)).unwrap();
                self.present.remove(&id);
                self.coverage.interrupted += 1;
                self.note(format!("interrupted sweep removed {}", id.short()));
            }
        }
    }

    /// Collection must refuse to run while this process holds a handle.
    fn blocked(&mut self) {
        self.store();
        let candidates: Vec<RevisionId> = self.present.iter().copied().collect();
        let before = listing(&self.dir);
        let apply = self.rng.chance(50);
        let result = collect(&self.dir, &candidates, apply);
        self.note(format!("blocked collect apply={apply}"));
        assert!(
            would_block(&result),
            "collected under an open handle: {result:?}\n{}",
            self.context()
        );
        assert_eq!(before, listing(&self.dir), "{}", self.context());
        self.coverage.blocked += 1;
    }

    fn candidates(&mut self) -> Vec<RevisionId> {
        let mut ids = Vec::new();
        for draft in &self.drafts {
            if self.rng.chance(60) {
                ids.push(draft.change.revision_id());
            }
        }
        if self.rng.chance(30) {
            ids.push(unknown(u8::try_from(self.rng.below(4)).unwrap()));
        }
        if let Some(&repeat) = ids.first().filter(|_| self.rng.chance(30)) {
            ids.push(repeat);
        }
        // The order of the request never matters.
        for i in (1..ids.len()).rev() {
            let j = self.rng.below(i + 1);
            ids.swap(i, j);
        }
        ids
    }

    fn collect_and_check(&mut self, apply: bool) {
        drop(self.store.take());
        let candidates = self.candidates();
        let requested = sorted(candidates.iter().copied());
        let mut expected = Collection {
            eligible: Vec::new(),
            protected: Vec::new(),
            absent: Vec::new(),
            bytes: 0,
        };
        for &id in &requested {
            if !self.present.contains(&id) {
                self.coverage.absent += 1;
                expected.absent.push(id);
            } else if self.protected(id) {
                self.count_protection(id);
                expected.protected.push(id);
            } else {
                expected.bytes += record_len(&self.dir, id);
                expected.eligible.push(id);
            }
        }

        let before = listing(&self.dir);
        let result = collect(&self.dir, &candidates, apply);
        self.note(format!(
            "collect apply={apply} {} requested: {result:?}",
            requested.len()
        ));
        let collection = match result {
            Ok(collection) => collection,
            Err(err) => panic!("collect failed: {err}\n{}", self.context()),
        };
        assert_eq!(collection, expected, "{}", self.context());

        let mut remaining = before;
        if apply {
            for &id in &expected.eligible {
                self.coverage.collected += 1;
                remaining.remove(&revision_name(id)).unwrap();
                self.present.remove(&id);
            }
        }
        assert_eq!(
            listing(&self.dir),
            remaining,
            "collection changed something other than the eligible drafts\n{}",
            self.context()
        );
        if apply {
            let retry = collect(&self.dir, &candidates, false).unwrap();
            assert!(retry.eligible.is_empty(), "{}", self.context());
            assert_eq!(retry.protected, expected.protected, "{}", self.context());
        }
        self.check_store();
    }

    fn check_store(&mut self) {
        let index = self.store().rebuild().unwrap();
        let present: Vec<RevisionId> = self.present.iter().copied().collect();
        let decisions: Vec<DecisionId> = self.decisions.keys().copied().collect();
        let releases: Vec<_> = self.releases.keys().copied().collect();
        let context = self.context();
        assert_eq!(index.revisions, present, "{context}");
        assert_eq!(index.decisions, decisions, "{context}");
        assert_eq!(index.releases, releases, "{context}");
        assert_eq!(index.snapshots, sorted_trees(&self.bases), "{context}");
        for (who, &holder) in self.owners.clone().iter().enumerate() {
            let held = sorted(self.store().pinned_revisions(holder).unwrap());
            let expected: Vec<RevisionId> = self
                .pins
                .iter()
                .filter(|&&(owner, _)| owner == who)
                .map(|&(_, id)| id)
                .collect();
            assert_eq!(held, expected, "owner {who}\n{context}");
        }
        for &id in &self.present.clone() {
            self.store().revision(id).unwrap();
        }
    }
}

fn sorted_trees(bases: &[Snapshot]) -> Vec<litze::TreeId> {
    let mut trees: Vec<_> = bases.iter().map(Snapshot::tree_id).collect();
    trees.sort_unstable();
    trees
}
