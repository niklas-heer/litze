//! Wall-clock costs of explicit local garbage collection.
//!
//! Each sample builds the same fixture in a new directory: obsolete drafts,
//! revisions held by two workspace owners (one released again), conflicting
//! drafts settled by a stored decision, a released draft, drafts nobody
//! selected and IDs that were never stored. Only `collect` calls are timed.
//! Verification runs outside the timer. Run with `--release` on the
//! filesystem of interest: `cargo run --release --example gc_cost [PARENT]`.

mod support;

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use litze::{BlobId, Change, Check, ComposeError, RevisionId, Snapshot, compose};
use litze_store::{Collection, collect};
use support::ExampleDir;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const WARMUPS: usize = 3;
const SAMPLES: usize = 30;
const BASE_FILES: usize = 256;
const OBSOLETE: usize = 24;
const UNSELECTED: usize = 4;

fn change(base: &Snapshot, name: &str, path: &str, content: &str) -> Change {
    let mut workspace = base.fork(name);
    workspace.write(path, content);
    workspace.change()
}

fn sorted(mut ids: Vec<RevisionId>) -> Vec<RevisionId> {
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Name, length and inode of every directory entry, pins included.
fn listing(path: &Path) -> Result<BTreeMap<String, (u64, u64)>> {
    use std::os::unix::fs::MetadataExt;
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "non UTF-8 name")?;
        entries.insert(name, (meta.len(), meta.ino()));
    }
    Ok(entries)
}

fn logical_bytes(entries: &BTreeMap<String, (u64, u64)>) -> u64 {
    entries.values().map(|(len, _)| len).sum()
}

/// The exact request and expected classification for one sample.
struct Fixture {
    directory: ExampleDir,
    path: PathBuf,
    candidates: Vec<RevisionId>,
    eligible: Vec<RevisionId>,
    protected: Vec<RevisionId>,
    absent: Vec<RevisionId>,
    unselected: Vec<RevisionId>,
    release: litze::CandidateId,
    decision: litze::DecisionId,
    owners: [(BlobId, Vec<RevisionId>); 2],
}

fn fixture(root: &Path, base: &Snapshot) -> Result<Fixture> {
    let directory = ExampleDir::create(root)?;
    let mut store = directory.open()?;
    let path = store.backend_mut().path().to_path_buf();
    let tree = store.put_snapshot(base)?;
    let mut put = |name: &str, file: usize, content: &str| -> Result<RevisionId> {
        Ok(store.put_revision(&change(base, name, &format!("file-{file}"), content))?)
    };

    let mut obsolete = vec![];
    for i in 0..OBSOLETE {
        obsolete.push(put(&format!("draft-{i}"), i, &format!("{i:0>1024}"))?);
    }
    let mut held = vec![];
    for i in 0..4 {
        held.push(put(&format!("held-{i}"), 100 + i, &format!("{i:h>1024}"))?);
    }
    let mut unselected = vec![];
    for i in 0..UNSELECTED {
        unselected.push(put(&format!("idle-{i}"), 200 + i, &format!("{i:u>1024}"))?);
    }
    let left_change = change(base, "left", "file-250", &"l".repeat(1024));
    let right_change = change(base, "right", "file-250", &"r".repeat(1024));
    let left = store.put_revision(&left_change)?;
    let right = store.put_revision(&right_change)?;
    let Err(ComposeError::Conflicts(conflicts)) = compose(base, &[left_change, right_change])
    else {
        return Err("expected a conflict".into());
    };
    let decision = store.put_decision(&conflicts.first().ok_or("no conflict")?.choose("left")?)?;
    let released_change = change(base, "released", "file-251", &"p".repeat(1024));
    let released = store.put_revision(&released_change)?;
    let candidate = compose(base, &[released_change])?;
    let pass = Check::new("fixture", |_| Ok(()));
    let release = store
        .publish(&candidate.check(&[&pass]), tree, &[released], &[])?
        .candidate;

    // Owner A holds h0..h2 and later releases h1. Owner B shares h2.
    let owner_a = BlobId::of(b"gc-cost owner a");
    let owner_b = BlobId::of(b"gc-cost owner b");
    let [h0, h1, h2, h3] = held.as_slice() else {
        return Err("expected four held revisions".into());
    };
    for id in [*h0, *h1, *h2] {
        store.pin_revision(owner_a, id)?;
    }
    for id in [*h2, *h3] {
        store.pin_revision(owner_b, id)?;
    }
    store.unpin_revision(owner_a, *h1)?;
    drop(store);

    let absent = sorted(vec![
        change(base, "never-a", "file-0", "never").revision_id(),
        change(base, "never-b", "file-1", "never").revision_id(),
    ]);
    let mut eligible = obsolete;
    eligible.push(*h1);
    let protected = sorted(vec![*h0, *h2, *h3, left, right, released]);
    let mut candidates: Vec<_> = eligible
        .iter()
        .chain(&protected)
        .chain(&absent)
        .copied()
        .collect();
    // Repeated IDs must classify once.
    candidates.extend(eligible.first().copied());
    candidates.extend(protected.first().copied());
    candidates.reverse();
    Ok(Fixture {
        directory,
        path,
        candidates,
        eligible: sorted(eligible),
        protected,
        absent,
        unselected,
        release,
        decision,
        owners: [
            (owner_a, sorted(vec![*h0, *h2])),
            (owner_b, sorted(vec![*h2, *h3])),
        ],
    })
}

fn expect(label: &str, got: &Collection, want: &Collection) -> Result<()> {
    if got == want {
        Ok(())
    } else {
        Err(format!("{label}: expected {want:?}, got {got:?}").into())
    }
}

/// Checks the store after a sweep without timing it.
fn verify_swept(fixture: &Fixture) -> Result<()> {
    let store = fixture.directory.open()?;
    for id in &fixture.eligible {
        match store.revision(*id) {
            Err(litze_store::Error::Missing { .. }) => {}
            Ok(_) => return Err("an eligible revision survived".into()),
            Err(err) => return Err(err.into()),
        }
    }
    for id in fixture.protected.iter().chain(&fixture.unselected) {
        store.revision(*id)?;
    }
    store.decision(fixture.decision)?;
    store.release(fixture.release)?;
    for (owner, held) in &fixture.owners {
        if store.pinned_revisions(*owner)? != *held {
            return Err("a sweep changed the pins".into());
        }
    }
    let index = store.rebuild()?;
    let remaining = sorted(
        fixture
            .protected
            .iter()
            .chain(&fixture.unselected)
            .copied()
            .collect(),
    );
    if index.revisions != remaining || index.releases != [fixture.release] {
        return Err("the rebuilt index differs from the expected survivors".into());
    }
    Ok(())
}

#[derive(Default)]
struct Samples {
    preview: Vec<Duration>,
    apply: Vec<Duration>,
    retry: Vec<Duration>,
}

/// Facts about one sample's store, reported once.
#[derive(PartialEq, Eq)]
struct Sizes {
    before_files: usize,
    before_bytes: u64,
    after_files: usize,
    after_bytes: u64,
    reclaimed: u64,
}

fn sample(root: &Path, base: &Snapshot, samples: &mut Samples) -> Result<Sizes> {
    let fixture = fixture(root, base)?;
    let before = listing(&fixture.path)?;

    let start = Instant::now();
    let preview = std::hint::black_box(collect(&fixture.path, &fixture.candidates, false)?);
    samples.preview.push(start.elapsed());
    let mut want = Collection {
        eligible: fixture.eligible.clone(),
        protected: fixture.protected.clone(),
        absent: fixture.absent.clone(),
        bytes: preview.bytes,
    };
    expect("preview", &preview, &want)?;
    if listing(&fixture.path)? != before {
        return Err("preview modified the store".into());
    }

    let start = Instant::now();
    let applied = std::hint::black_box(collect(&fixture.path, &fixture.candidates, true)?);
    samples.apply.push(start.elapsed());
    expect("apply", &applied, &want)?;
    let after = listing(&fixture.path)?;
    let reclaimed = logical_bytes(&before)
        .checked_sub(logical_bytes(&after))
        .ok_or("apply grew the store")?;
    let removed = before
        .len()
        .checked_sub(after.len())
        .ok_or("apply added files")?;
    let unchanged = after
        .iter()
        .all(|(name, entry)| before.get(name) == Some(entry));
    if reclaimed != applied.bytes || removed != fixture.eligible.len() || !unchanged {
        return Err(format!(
            "apply reported {} bytes but removed {reclaimed} bytes in {removed} files",
            applied.bytes,
        )
        .into());
    }
    verify_swept(&fixture)?;

    let start = Instant::now();
    let retried = std::hint::black_box(collect(&fixture.path, &fixture.candidates, true)?);
    samples.retry.push(start.elapsed());
    want.eligible = vec![];
    want.absent = sorted(
        fixture
            .absent
            .iter()
            .chain(&fixture.eligible)
            .copied()
            .collect(),
    );
    want.bytes = 0;
    expect("retry", &retried, &want)?;
    if listing(&fixture.path)? != after {
        return Err("an empty retry modified the store".into());
    }
    verify_swept(&fixture)?;

    Ok(Sizes {
        before_files: before.len(),
        before_bytes: logical_bytes(&before),
        after_files: after.len(),
        after_bytes: logical_bytes(&after),
        reclaimed,
    })
}

fn report(label: &str, samples: &mut [Duration]) -> Result<()> {
    samples.sort_unstable();
    let ms = |p: usize| {
        let rank = (samples.len() * p).div_ceil(100);
        samples
            .get(rank.saturating_sub(1))
            .map(|d| d.as_secs_f64() * 1000.0)
            .ok_or("no measurements")
    };
    println!(
        "{label:<18} {:>4} {:>10.3} {:>10.3} {:>10.3}",
        samples.len(),
        ms(50)?,
        ms(95)?,
        ms(100)?
    );
    Ok(())
}

fn main() -> Result<()> {
    if cfg!(debug_assertions) {
        return Err("Use --release for measurements.".into());
    }
    let root = std::env::args_os()
        .nth(1)
        .map_or_else(|| PathBuf::from("scratch"), PathBuf::from);
    fs::create_dir_all(&root)?;
    println!(
        "{} {} in {} (warm OS cache, no eviction)",
        std::env::consts::OS,
        std::env::consts::ARCH,
        root.display()
    );
    let base = Snapshot::new((0..BASE_FILES).map(|i| (format!("file-{i}"), "x".repeat(1024))));
    for _ in 0..WARMUPS {
        sample(&root, &base, &mut Samples::default())?;
    }
    let mut samples = Samples::default();
    let mut sizes = None;
    for _ in 0..SAMPLES {
        let observed = sample(&root, &base, &mut samples)?;
        if sizes.as_ref().is_some_and(|prior| prior != &observed) {
            return Err("fixture size changed between samples".into());
        }
        sizes = Some(observed);
    }
    let sizes = sizes.ok_or("no samples")?;
    println!(
        "1 tree of {BASE_FILES} files, {OBSOLETE} obsolete + 1 released hold, \
         3 held by 2 owners, 1 decision (2 participants), 1 release, \
         {UNSELECTED} unselected, 2 absent IDs, 2 repeated IDs"
    );
    println!(
        "Before {} entries {} bytes, after {} entries {} bytes, removed {} logical bytes",
        sizes.before_files,
        sizes.before_bytes,
        sizes.after_files,
        sizes.after_bytes,
        sizes.reclaimed
    );
    println!("Operation             n     p50 ms     p95 ms     max ms");
    report("Preview", &mut samples.preview)?;
    report("Apply", &mut samples.apply)?;
    report("Empty retry", &mut samples.retry)
}
