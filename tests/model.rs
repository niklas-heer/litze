//! Independent small models of the public API. Only the test controls delivery.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::collections::BTreeSet;

use litze::{Check, Snapshot, View, compose, diagnosis::diagnose};

/// Each bit of a row says whether the check fails on one of the eight
/// selections of three changes. All 256 rows include repairs and broken bases.
#[test]
fn every_three_change_truth_table_matches_exhaustive_search() {
    let names = ["a", "b", "c"];
    let base = Snapshot::new([("start", "yes")]);
    let changes = names.map(|name| {
        let mut work = base.fork(name);
        work.write(name, "present");
        work.change()
    });
    let selected = |mask: u8| {
        names
            .iter()
            .enumerate()
            .filter(|(index, _)| mask & (1 << index) != 0)
            .map(|(_, name)| (*name).to_owned())
            .collect::<Vec<_>>()
    };
    for row in 0..=u8::MAX {
        let fails = move |mask: u8| row & (1 << mask) != 0;
        let check = Check::new("table", move |view| {
            let mask = u8::from(view.read("a").is_some())
                + 2 * u8::from(view.read("b").is_some())
                + 4 * u8::from(view.read("c").is_some());
            if fails(mask) {
                Err("failed".into())
            } else {
                Ok(())
            }
        });
        let result = diagnose(&base, &changes, &check, 8).unwrap();
        assert!(result.complete);
        let minimal: BTreeSet<_> = (0_u8..8)
            .filter(|&m| fails(m) && !(0..m).any(|s| s & m == s && fails(s)))
            .map(selected)
            .collect();
        let largest: BTreeSet<_> = (0_u8..8)
            .filter(|&m| {
                !fails(m) && !(0_u8..8).any(|s| s.count_ones() > m.count_ones() && !fails(s))
            })
            .map(selected)
            .collect();
        assert_eq!(
            result.minimal_failing.into_iter().collect::<BTreeSet<_>>(),
            minimal,
            "failures {row:08b}"
        );
        assert_eq!(
            result.largest_passing.into_iter().collect::<BTreeSet<_>>(),
            largest,
            "passes {row:08b}"
        );
    }
}

// Six named files and one vacant path. A move and an edit on the same
// original file arrive independently, then the combined result becomes
// the base of the next round. Slot numbers are the model's file identities.
#[test]
fn moved_files_keep_their_contents_and_identity_across_generations() {
    for seed in 0..6 {
        let mut slots = ["a", "b", "c", "d", "e", "f"];
        let mut free = "spare";
        let mut contents = slots.map(|s| format!("start-{s}"));
        let mut base = Snapshot::new(slots.into_iter().zip(&contents));
        let identities = slots.map(|path| base.file_id(path).unwrap());
        for step in 0..36 {
            let moving = (seed + step) % slots.len();
            let edited = (moving + step / slots.len()) % slots.len();
            let mut mover = base.fork("move");
            let mut writer = base.fork("write");
            mover.rename(slots[moving], free).unwrap();
            contents[edited] = format!("round-{step}");
            writer.write(slots[edited], &contents[edited]);
            let mut changes = [mover.change(), writer.change()];
            let forward = compose(&base, &changes).unwrap();
            changes.reverse();
            let reverse = compose(&base, &changes).unwrap();
            assert_eq!(forward.id(), reverse.id());
            assert_eq!(forward.materialize(), reverse.materialize());
            std::mem::swap(&mut slots[moving], &mut free);
            base = forward.materialize();
            assert_eq!(base.len(), slots.len());
            assert_eq!(base.read(free), None);
            for (i, path) in slots.iter().enumerate() {
                assert_eq!(
                    base.file_id(path),
                    Some(identities[i]),
                    "seed {seed}, step {step}"
                );
                assert_eq!(
                    base.read_str(path),
                    Some(contents[i].as_str()),
                    "seed {seed}, step {step}"
                );
            }
        }
    }
}

/// Resolve two independent conflicts and keep a concurrent rename and write.
/// Both the decisions and the six revisions can arrive in any order.
#[test]
fn mixed_delivery_replays_the_same_decisions_and_same_search() {
    fn permute<T>(tail: &mut [T], start: usize, visit: &mut impl FnMut(&[T])) {
        if start == tail.len() {
            visit(tail);
        }
        for pos in start..tail.len() {
            tail.swap(start, pos);
            permute(tail, start + 1, visit);
            tail.swap(start, pos);
        }
    }

    let base = Snapshot::new([("a", "0"), ("b", "0"), ("c", "0")]);
    let mut changes = ["alfa", "bravo", "charlie", "delta", "echo", "foxtrot"].map(|name| {
        let mut ws = base.fork(name);
        match name {
            "alfa" | "bravo" => ws.write("a", name),
            "charlie" | "delta" => ws.write("b", name),
            "echo" => ws.rename("c", "moved").unwrap(),
            _ => ws.write("c", name),
        }
        ws.change()
    });
    let Err(litze::ComposeError::Conflicts(conflicts)) = compose(&base, &changes) else {
        unreachable!("two competing writes at both a and b");
    };
    assert_eq!(conflicts.len(), 2);
    let mut choices = [
        conflicts[0].choose("alfa").unwrap(),
        conflicts[1].choose("delta").unwrap(),
    ];
    let reference = litze::compose_with(&base, &changes, &choices).unwrap();
    let expected = reference.materialize();
    assert_eq!(expected.read_str("a"), Some("alfa"));
    assert_eq!(expected.read_str("b"), Some("delta"));
    assert_eq!(expected.read_str("moved"), Some("foxtrot"));
    assert_eq!(expected.file_id("moved"), base.file_id("c"));
    assert_eq!(expected.read("c"), None);
    let rule = Check::new("probe", |_| Ok(()));
    let search = |order: &[litze::Change]| {
        serde_json::to_value(diagnose(&base, order, &rule, 4).unwrap()).unwrap()
    };
    let report = search(&changes);
    let mut visits = 0;
    permute(&mut changes, 0, &mut |order| {
        assert_eq!(
            compose(&base, order).unwrap_err(),
            litze::ComposeError::Conflicts(conflicts.clone())
        );
        assert_eq!(search(order), report);
        for _ in 0..2 {
            choices.reverse();
            let candidate = litze::compose_with(&base, order, &choices).unwrap();
            assert_eq!(candidate.id(), reference.id());
            assert_eq!(candidate.materialize(), expected);
            visits += 1;
        }
    });
    assert_eq!(visits, 1440);
}

/// Identical bytes can belong to two files. Conversely a write can follow a
/// move. Neither conclusion can be derived by comparing conflict bytes alone.
#[test]
fn diagnosis_respects_file_identity_when_changes_move_files() {
    let base = Snapshot::new([("x", "old"), ("y", "old")]);
    let mut left = base.fork("a");
    left.rename("x", "left").unwrap();
    let mut right = base.fork("b");
    right.rename("x", "right").unwrap();
    let mut edit = base.fork("c");
    edit.write("x", "new");
    let mut collide = base.fork("d");
    collide.rename("y", "left").unwrap();
    let rule = Check::new("probe", |_| Ok(()));
    let changes = [
        left.change(),
        right.change(),
        edit.change(),
        collide.change(),
    ];
    let report = diagnose(&base, &changes, &rule, 16).unwrap();
    assert!(report.complete, "{report:?}");
    // a+b diverge, a+d collide. Every other pair composes.
    assert_eq!(report.conflicting, Some(6));
    assert_eq!(report.checks_run, 10);
    assert_eq!(report.largest_passing, [["b", "c", "d"]]);
    for mask in 0..16 {
        let selection = changes
            .iter()
            .enumerate()
            .filter(|(index, _)| mask & (1 << index) != 0)
            .map(|(_, change)| change.clone())
            .collect::<Vec<_>>();
        let names = selection
            .iter()
            .map(litze::Change::name)
            .collect::<Vec<_>>();
        let expected = if selection.is_empty() || compose(&base, &selection).is_ok() {
            litze::diagnosis::Status::Pass
        } else {
            litze::diagnosis::Status::Conflict
        };
        let observed = report
            .records
            .iter()
            .find(|r| r.changes == names)
            .map_or(litze::diagnosis::Status::Conflict, |r| r.status);
        assert_eq!(observed, expected, "mask {mask:04b}");
    }
}

/// Snapshotting and reloading the same private work must agree with the
/// workspace view, even after reusing a vacant path and undoing a move.
#[test]
fn private_edits_survive_freezing_and_replay() {
    let paths = ["a", "b", "c", "d", "e"];
    let base = Snapshot::new([("a", "A"), ("b", "B"), ("c", "C")]);
    for seed in 1_u64..=32 {
        let mut state = seed;
        let mut next = |limit: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            usize::try_from(state >> 32).unwrap() % limit
        };
        let mut ws = base.fork("writer");
        for step in 0..100 {
            let from = paths[next(paths.len())];
            let to = paths[next(paths.len())];
            match next(5) {
                0 => ws.write(from, format!("{step}")),
                1 => {
                    let _ = ws.delete(from);
                }
                2 => ws.revert(from),
                _ => {
                    let _ = ws.rename(from, to);
                }
            }
            let change = ws.change();
            let replay = litze::Change::from_record(&base, &change.to_record()).unwrap();
            assert_eq!(change.revision_id(), replay.revision_id());
            let snapshot = compose(&base, &[replay]).unwrap().materialize();
            assert_eq!(ws.paths(), snapshot.paths(), "seed {seed}, step {step}");
            let mut ids = BTreeSet::new();
            for path in ws.paths() {
                assert_eq!(
                    ws.read(path),
                    snapshot.read(path),
                    "seed {seed}, step {step}, {path}"
                );
                assert!(ids.insert(snapshot.file_id(path).unwrap()));
            }
            for (source, dest) in ws.renames() {
                assert_eq!(
                    base.file_id(source),
                    snapshot.file_id(dest),
                    "seed {seed}, step {step}"
                );
            }
        }
    }
}

/// Every graph on five vertices has ten possible edges. Give each edge
/// its own file so we can compare Litze's counts with direct enumeration.
#[test]
fn conflict_counts_match_all_five_change_graphs() {
    let base = Snapshot::new([("start", "")]);
    let rule = Check::new("probe", |_| Ok(()));
    let edges: Vec<_> = (0..5).flat_map(|i| (0..i).map(move |j| (i, j))).collect();
    for graph in 0..1_u32 << edges.len() {
        let mut work = ["a", "b", "c", "d", "e"].map(|name| base.fork(name));
        let mut pairs = Vec::new();
        for (index, &(i, j)) in edges.iter().enumerate() {
            if graph & (1 << index) != 0 {
                let path = format!("edge-{index}");
                work[i].write(&path, "left");
                work[j].write(&path, "right");
                pairs.push((1_u32 << i) | (1 << j));
            }
        }
        let result = diagnose(&base, &work.map(|ws| ws.change()), &rule, 2).unwrap();
        let mut unknown = vec![0_u64; 6];
        // The two evaluations cover the empty and full selections.
        for mask in 1_u32..31 {
            if !pairs.iter().any(|pair| mask & pair == *pair) {
                unknown[mask.count_ones() as usize] += 1;
            }
        }
        assert_eq!(result.untested_by_size, Some(unknown), "graph {graph:010b}");
    }
}
