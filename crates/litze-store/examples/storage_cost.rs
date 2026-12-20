//! Wall-clock costs for the local store. Run on the filesystem of interest.

mod support;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use litze::{Check, Snapshot, compose};
use support::ExampleDir;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn time<T, E>(
    samples: &mut Vec<Duration>,
    op: impl FnOnce() -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    let start = Instant::now();
    let result = std::hint::black_box(op()?);
    samples.push(start.elapsed());
    Ok(result)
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
        eprintln!("Debug build. Use --release for measurements.");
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
    let base = Snapshot::new((0..1000).map(|i| (format!("file-{i}"), "x".repeat(1024))));
    measure(&root, &base, 10, 2, false)?;
    measure(&root, &base, 100, 30, true)
}

fn measure(
    root: &Path,
    base: &Snapshot,
    count: usize,
    scans: usize,
    report_results: bool,
) -> Result<()> {
    let mut snapshots = vec![];
    for _ in 0..scans {
        let fresh = ExampleDir::create(root)?;
        let mut storage = fresh.open()?;
        if time(&mut snapshots, || storage.put_snapshot(base))? != base.tree_id() {
            return Err("wrote the wrong tree".into());
        }
    }
    let directory = ExampleDir::create(root)?;
    let mut store = directory.open()?;
    let tree = store.put_snapshot(base)?;
    let mut pending = vec![];
    let mut writes = vec![];
    let mut reads = vec![];
    let mut publishes = vec![];
    let mut retries = vec![];
    let mut rebuilds = vec![];
    let mut revisions = vec![];
    let mut releases = vec![];
    for i in 0..count {
        let mut workspace = base.fork(format!("agent-{i}"));
        let path = format!("file-{i}");
        let bytes = format!("{i:0>1024}");
        workspace.write(&path, &bytes);
        let change = workspace.change();
        let id = time(&mut writes, || store.put_revision(&change))?;
        revisions.push(id);
        let restored = time(&mut reads, || store.revision(id))?;
        if restored.revision_id() != change.revision_id() {
            return Err("loaded the wrong revision".into());
        }
        let candidate = compose(base, &[change])?;
        let check = Check::new("edited content", move |view| {
            if view.read_str(&path) == Some(bytes.as_str()) {
                Ok(())
            } else {
                Err("missing edit".into())
            }
        });
        let checked = candidate.check(&[&check]);
        let release = time(&mut publishes, || store.publish(&checked, tree, &[id], &[]))?;
        if release.evidence != checked.evidence_id() || release.candidate != candidate.id() {
            return Err("publication did not preserve the checked candidate".into());
        }
        releases.push(candidate.id());
        pending.push((id, candidate, check, release));
    }
    drop(store);
    // Retry in submission order, after the entire batch has been written.
    for (id, candidate, check, release) in pending {
        let checked = candidate.check(&[&check]);
        let retry = time(&mut retries, || -> Result<_> {
            Ok(directory.open()?.publish(&checked, tree, &[id], &[])?)
        })?;
        if retry != release {
            return Err("retry changed the release".into());
        }
    }
    revisions.sort_unstable();
    releases.sort_unstable();
    let mut size = 0;
    for entry in fs::read_dir(directory.open()?.backend_mut().path())? {
        size += entry?.metadata()?.len();
    }
    for _ in 0..scans {
        let index = time(&mut rebuilds, || -> Result<_> {
            Ok(directory.open()?.rebuild()?)
        })?;
        if index.snapshots != [tree]
            || index.revisions != revisions
            || index.releases != releases
            || !index.decisions.is_empty()
        {
            return Err("rebuilt index differs from the original records".into());
        }
    }
    if !report_results {
        return Ok(());
    }
    println!("1 tree, 100 revisions, 100 releases, {size} bytes");
    println!("Operation             n     p50 ms     p95 ms     max ms");
    report("Save snapshot", &mut snapshots)?;
    report("Save revision", &mut writes)?;
    report("Read revision", &mut reads)?;
    report("Publish", &mut publishes)?;
    report("Open and retry", &mut retries)?;
    report("Open and rebuild", &mut rebuilds)
}
