//! Deterministic crash simulation of the real [`Store`] over a simulated
//! directory that keeps written and durable bytes apart.
//!
//! Replay one seeded sequence with its event trace:
//!
//! ```text
//! LITZE_SIM_SEED=17 LITZE_SIM_TRACE=1 cargo test -p litze-store --test simulation seeded -- --nocapture
//! ```
//!
//! Run a larger search with `LITZE_SIM_SEEDS=5000 LITZE_SIM_STEPS=120`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::missing_panics_doc
)]

#[path = "simulation/harness.rs"]
mod harness;
#[path = "simulation/replay.rs"]
mod replay;
#[path = "simulation/world.rs"]
mod world;

use harness::{Action, Harness, Universe, Violation, release_matches};
use world::{Fault, Reboot, Rng, World};

/// Actions that build every record kind, in dependency order.
const CHAIN: [Action; 7] = [
    Action::Snapshot,
    Action::Revision(0),
    Action::Revision(1),
    Action::Revision(2),
    Action::Decision(0),
    Action::Publish(Universe::CHOSE_A),
    Action::Publish(0),
];

fn ensure(result: Result<(), Violation>) {
    if let Err(violation) = result {
        panic!("{violation}");
    }
}

fn env_number(name: &str) -> Option<u64> {
    let value = std::env::var(name).ok()?;
    Some(
        value
            .parse()
            .unwrap_or_else(|_| panic!("{name} must be a number, got {value:?}")),
    )
}

/// The backend calls `action` makes after `prereqs`.
fn calls_of(universe: &Universe, prereqs: &[Action], action: Action) -> Vec<String> {
    let mut harness = Harness::prepared(universe, prereqs).unwrap_or_else(|v| panic!("{v}"));
    assert!(
        harness
            .act(0, action, None, Reboot::Lose)
            .unwrap_or_else(|v| panic!("{v}"))
    );
    harness.last_calls
}

fn crash_modes(salt: u64) -> [Reboot; 3] {
    [Reboot::Lose, Reboot::Keep, Reboot::Mixed(salt)]
}

/// Cut every storage call of every record kind: crash before it, crash
/// after it (lost reply), fail it with and without effect and race another
/// writer. Then retry, retry again and crash.
#[test]
fn every_cut_recovers_and_retries_idempotently() {
    let universe = Universe::new();
    for (k, &target) in CHAIN.iter().enumerate() {
        let prereqs = &CHAIN[..k];
        let calls = calls_of(&universe, prereqs, target);
        for (offset, call) in calls.iter().enumerate() {
            let mut cases: Vec<(Fault, Reboot)> = Vec::new();
            for mode in crash_modes(offset as u64 * 31 + k as u64) {
                cases.push((Fault::CrashBefore, mode));
                cases.push((Fault::CrashAfter, mode));
            }
            if call.starts_with("install(") {
                cases.push((Fault::RaceEqual, Reboot::Lose));
            }
            for fault in [Fault::FailBefore, Fault::FailAfter] {
                cases.push((fault, Reboot::Lose));
            }
            for (fault, mode) in cases {
                let mut h = Harness::prepared(&universe, prereqs).unwrap_or_else(|v| panic!("{v}"));
                let result = (|| {
                    let acknowledged = h.act(0, target, Some((offset, fault)), mode)?;
                    if fault == Fault::RaceEqual {
                        if !acknowledged {
                            return Err(Violation("matching race winner was refused".into()));
                        }
                        // A retry would hide a missing sync in the race path.
                        h.crash(Reboot::Lose)?;
                    }
                    if h.last_fired != Some(fault) {
                        return Err(Violation("the armed fault did not fire".into()));
                    }
                    let retry = offset % 2;
                    if !h.act(retry, target, None, Reboot::Lose)? {
                        return Err(Violation("retry was refused".into()));
                    }
                    let records = h.world.borrow().records();
                    if !h.act(1 - retry, target, None, Reboot::Lose)? {
                        return Err(Violation("second retry was refused".into()));
                    }
                    if h.world.borrow().records() != records {
                        return Err(Violation("second retry wrote new records".into()));
                    }
                    h.crash(Reboot::Lose)
                })();
                if let Err(violation) = result {
                    panic!(
                        "{}",
                        h.report(&format!(
                            "{target:?} cut at call {offset} ({call}) with {fault:?}, {mode:?}: {violation}"
                        ))
                    );
                }
            }
        }
    }
}

/// A dependency whose final directory sync failed is visible but not
/// durable. A write that references it must make it durable before naming
/// it: no crash during that write may keep the new record without its
/// dependency, and an acknowledged write keeps both across later writes.
#[test]
fn visible_but_unsynced_dependency_becomes_durable() {
    let universe = Universe::new();
    let rows: [(&[Action], Action, Action, Action); 4] = [
        (
            &[],
            Action::Snapshot,
            Action::Revision(0),
            Action::Revision(2),
        ),
        (
            &[Action::Snapshot, Action::Revision(0)],
            Action::Revision(1),
            Action::Decision(0),
            Action::Revision(2),
        ),
        (
            &[Action::Snapshot, Action::Revision(0), Action::Revision(1)],
            Action::Decision(0),
            Action::Publish(Universe::CHOSE_A),
            Action::Revision(2),
        ),
        (
            &[Action::Snapshot],
            Action::Revision(2),
            Action::Publish(0),
            Action::Revision(0),
        ),
    ];
    for (prereqs, dependency, dependent, later) in rows {
        let calls = calls_of(&universe, prereqs, dependency);
        let sync = calls
            .iter()
            .rposition(|call| call == "sync_dir")
            .expect("persist ends with a directory sync");
        let key = calls
            .iter()
            .rev()
            .find_map(|call| call.strip_prefix("install(")?.strip_suffix(')'))
            .expect("persist installs the record")
            .to_owned();
        let mut dry = Harness::prepared(&universe, prereqs).unwrap_or_else(|v| panic!("{v}"));
        ensure(leave_unsynced(&mut dry, dependency, sync, &key));
        ensure(dry.act(1, dependent, None, Reboot::Lose).map(drop));
        let mut cases = vec![None];
        for offset in 0..dry.last_calls.len() {
            for fault in [Fault::CrashBefore, Fault::CrashAfter] {
                for mode in [Reboot::Lose, Reboot::Keep] {
                    cases.push(Some((offset, fault, mode)));
                }
                for salt in 0..6 {
                    cases.push(Some((offset, fault, Reboot::Mixed(salt))));
                }
            }
        }
        for case in cases {
            let mut h = Harness::prepared(&universe, prereqs).unwrap_or_else(|v| panic!("{v}"));
            let result = (|| {
                leave_unsynced(&mut h, dependency, sync, &key)?;
                if let Some((offset, fault, mode)) = case {
                    // The comparison after the crash rejects a dependent
                    // that survived without its dependency.
                    h.act(1, dependent, Some((offset, fault)), mode)?;
                    for action in [dependency, dependent] {
                        if !h.act(0, action, None, Reboot::Lose)? {
                            return Err(Violation(format!("retry of {action:?} was refused")));
                        }
                    }
                } else {
                    if !h.act(1, dependent, None, Reboot::Lose)? {
                        return Err(Violation("dependent refused a visible dependency".into()));
                    }
                    if !h.world.borrow().is_durable(&key) {
                        return Err(Violation(format!(
                            "{key} acknowledged as dependency, not durable"
                        )));
                    }
                    h.act(0, later, None, Reboot::Lose)?;
                }
                h.crash(Reboot::Lose)
            })();
            if let Err(violation) = result {
                panic!(
                    "{}",
                    h.report(&format!(
                        "{dependency:?} then {dependent:?} with {case:?}: {violation}"
                    ))
                );
            }
        }
    }
}

/// Fail the final directory sync of `dependency`, leaving `key` visible
/// but not durable.
fn leave_unsynced(
    h: &mut Harness<'_>,
    dependency: Action,
    sync: usize,
    key: &str,
) -> Result<(), Violation> {
    if h.act(0, dependency, Some((sync, Fault::FailBefore)), Reboot::Lose)? {
        return Err(Violation("failed sync was acknowledged".into()));
    }
    let world = h.world.borrow();
    if !world.is_visible(key) || world.is_durable(key) {
        return Err(Violation(format!("{key} should be visible, not durable")));
    }
    Ok(())
}

/// The first distributed experiment: two agents edit one file offline, a
/// reviewer chooses agent-a, and the machine stops after recording the
/// release but before the reply. The retry returns the same release once,
/// with evidence that refers to the chosen revision, and both drafts stay
/// readable.
#[test]
fn two_conflicting_drafts_survive_a_lost_release_reply() {
    let universe = Universe::new();
    let mut h = Harness::new(&universe);
    let publish = Action::Publish(Universe::CHOSE_A);
    let result = (|| {
        for (agent, action) in [
            (0, Action::Snapshot),
            (1, Action::Snapshot),
            (0, Action::Revision(0)),
            (1, Action::Revision(1)),
            (0, Action::Decision(0)),
        ] {
            h.act(agent, action, None, Reboot::Lose)?;
        }
        let calls = calls_of(
            &universe,
            &[
                Action::Snapshot,
                Action::Revision(0),
                Action::Revision(1),
                Action::Decision(0),
            ],
            publish,
        );
        assert_eq!(calls.last().map(String::as_str), Some("sync_dir"));
        let installed = calls
            .iter()
            .rposition(|call| call.starts_with("install(release-"));
        assert!(installed.is_some(), "publish installs a release: {calls:?}");
        if h.act(
            0,
            publish,
            Some((calls.len() - 1, Fault::CrashAfter)),
            Reboot::Lose,
        )? {
            return Err(Violation("lost reply was acknowledged".into()));
        }
        let expected = &universe.expected[Universe::CHOSE_A];
        let (receipt, files) = h.stores[1]
            .restore(expected.candidate)
            .map_err(|e| Violation(e.to_string()))?;
        if !release_matches(&universe, &receipt, expected) || files.tree_id() != expected.tree {
            return Err(Violation("wrong release before retry".into()));
        }
        if !h.act(1, publish, None, Reboot::Lose)? {
            return Err(Violation("retry after lost reply was refused".into()));
        }
        if h.act(
            0,
            Action::Publish(Universe::CHOSE_A_OTHER_EVIDENCE),
            None,
            Reboot::Lose,
        )? {
            return Err(Violation("same candidate accepted other evidence".into()));
        }
        h.crash(Reboot::Keep)
    })();
    if let Err(violation) = result {
        panic!("{}", h.report(&violation.0));
    }

    let store = &h.stores[0];
    let expected = &universe.expected[Universe::CHOSE_A];
    let index = store.rebuild().unwrap();
    assert_eq!(index.releases, vec![expected.candidate]);
    let release = store.release(expected.candidate).unwrap();
    assert!(
        release_matches(&universe, &release, expected),
        "{release:?}"
    );
    let chosen = universe.decisions[0].clone();
    assert_eq!(chosen.chosen(), universe.changes[0].revision_id());
    assert_eq!(release.decisions, vec![chosen.id()]);
    assert_eq!(store.decision(chosen.id()).unwrap(), chosen);
    for draft in &universe.changes[..2] {
        assert_eq!(&store.revision(draft.revision_id()).unwrap(), draft);
    }
}

/// Run one seeded sequence of writes, faults and crashes over two writers,
/// comparing the store with the model after every step.
fn run_seed(universe: &Universe, seed: u64, steps: usize) -> (Result<(), Violation>, Vec<String>) {
    let mut rng = Rng::new(seed);
    let mut h = Harness::new(universe);
    let actions = universe.actions();
    let result = (|| {
        for step in 0..steps {
            let mode = match rng.below(3) {
                0 => Reboot::Lose,
                1 => Reboot::Keep,
                _ => Reboot::Mixed(rng.next()),
            };
            h.trace.push(format!("step {step}"));
            if rng.below(12) == 0 {
                h.crash(mode)?;
                continue;
            }
            let mut action = actions[rng.below(actions.len())];
            if h.must_refuse(action) && rng.below(4) != 0 {
                // Mostly build on what exists, so sequences reach deep state.
                action = actions[rng.below(actions.len())];
            }
            let fault = (rng.below(3) == 0)
                .then(|| (rng.below(16), Fault::ALL[rng.below(Fault::ALL.len())]));
            h.act(rng.below(2), action, fault, mode)?;
        }
        h.crash(Reboot::Lose)
    })();
    (result, std::mem::take(&mut h.trace))
}

#[test]
fn seeded_sequences_match_the_durable_model() {
    let universe = Universe::new();
    let steps = env_number("LITZE_SIM_STEPS").map_or(40, |n| n as usize);
    let seeds = env_number("LITZE_SIM_SEED").map_or_else(
        || 1..=env_number("LITZE_SIM_SEEDS").unwrap_or(48),
        |seed| seed..=seed,
    );
    let verbose = std::env::var_os("LITZE_SIM_TRACE").is_some();
    for seed in seeds {
        let (result, trace) = run_seed(&universe, seed, steps);
        if verbose {
            eprintln!("seed {seed}:\n  {}", trace.join("\n  "));
        }
        if let Err(violation) = result {
            panic!(
                "seed {seed}: {violation}\nreplay: LITZE_SIM_SEED={seed} LITZE_SIM_STEPS={steps} \
                 LITZE_SIM_TRACE=1 cargo test -p litze-store --test simulation seeded -- --nocapture\ntrace:\n  {}",
                trace.join("\n  ")
            );
        }
    }
}

#[test]
fn a_seed_replays_the_same_trace() {
    let universe = Universe::new();
    let (first, trace) = run_seed(&universe, 7, 40);
    let (second, again) = run_seed(&universe, 7, 40);
    ensure(first);
    ensure(second);
    assert_eq!(trace, again);
    assert!(
        trace
            .iter()
            .any(|line| line.contains("then crash (reply lost)")),
        "seed 7 should interrupt a completed operation"
    );
}

#[test]
fn the_simulated_directory_loses_only_unsynced_state() {
    use litze_store::Backend;
    let world = World::shared();
    let mut sim = world::Sim::open(&world);
    sim.stage(b"durable").unwrap();
    sim.sync_staged().unwrap();
    sim.install("tree-a").unwrap();
    sim.clear_stage().unwrap();
    sim.sync_dir().unwrap();
    sim.stage(b"pending").unwrap();
    sim.install("tree-b").unwrap();
    assert!(world.borrow().is_durable("tree-a"));
    assert!(!world.borrow().is_durable("tree-b"));

    let mut lost = world.borrow().clone();
    lost.reboot(Reboot::Lose);
    assert_eq!(lost.names(), vec!["tree-a".to_owned()]);

    world.borrow_mut().reboot(Reboot::Keep);
    let sim = world::Sim::open(&world);
    assert_eq!(
        sim.read("tree-a").unwrap().as_deref(),
        Some(&b"durable"[..])
    );
    assert_eq!(sim.read("tree-b").unwrap().as_deref(), Some(&b"pen"[..]));
    assert_eq!(
        sim.keys().unwrap(),
        vec!["tree-a".to_owned(), "tree-b".to_owned()]
    );
    assert_eq!(
        world.borrow().names().len(),
        3,
        "the torn stage stays private"
    );
}

#[test]
fn competing_evidence_confirms_a_visible_release_before_reporting_conflict() {
    let universe = Universe::new();
    let prereqs = [
        Action::Snapshot,
        Action::Revision(0),
        Action::Revision(1),
        Action::Decision(0),
    ];
    let publish = Action::Publish(Universe::CHOSE_A);
    let calls = calls_of(&universe, &prereqs, publish);
    let expected = &universe.expected[Universe::CHOSE_A];
    let key = format!("release-{}", expected.candidate);
    let mut h = Harness::prepared(&universe, &prereqs).unwrap();
    ensure(leave_unsynced(&mut h, publish, calls.len() - 1, &key));
    // A read alone does not confirm durability.
    assert!(h.stores[1].release(expected.candidate).is_ok());
    assert!(!h.world.borrow().is_durable(&key));
    assert!(
        !h.act(
            1,
            Action::Publish(Universe::CHOSE_A_OTHER_EVIDENCE),
            None,
            Reboot::Lose
        )
        .unwrap()
    );
    assert!(h.world.borrow().is_durable(&key));
    ensure(h.crash(Reboot::Lose));
    let release = h.stores[0].release(expected.candidate).unwrap();
    assert!(release_matches(&universe, &release, expected));
}
