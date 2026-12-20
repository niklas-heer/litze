//! Measure the workspace API over a local origin directory and shared cache.
//! No FUSE is involved. Build separately in release mode.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use litze::{BlobId, Snapshot, TreeId};
use litze_mount::{Cache, Directory, Manifest, Source, Workspace};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const FILES: usize = 128;
const SIZE: usize = 4096;
const WARMUPS: usize = 3;
const SAMPLES: usize = 30;

/// Wraps the origin and counts every manifest load and blob download.
struct Counting {
    inner: Directory,
    manifests: Arc<AtomicUsize>,
    fetches: Arc<AtomicUsize>,
}

/// Shared view of one agent's download counters.
#[derive(Clone, Default)]
struct Counts {
    manifests: Arc<AtomicUsize>,
    fetches: Arc<AtomicUsize>,
}

impl Counts {
    fn source(&self, origin: &Path) -> Result<Box<dyn Source>> {
        Ok(Box::new(Counting {
            inner: Directory::open(origin)?,
            manifests: Arc::clone(&self.manifests),
            fetches: Arc::clone(&self.fetches),
        }))
    }

    fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }

    fn manifests(&self) -> usize {
        self.manifests.load(Ordering::SeqCst)
    }
}

impl Source for Counting {
    fn manifest(&self, tree: TreeId) -> std::io::Result<Manifest> {
        self.manifests.fetch_add(1, Ordering::SeqCst);
        self.inner.manifest(tree)
    }

    fn fetch(&self, blob: BlobId) -> std::io::Result<Vec<u8>> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        self.inner.fetch(blob)
    }
}

/// Removes a directory this run created, also when a check fails.
struct Owned(PathBuf);

impl Owned {
    fn create(path: PathBuf) -> Result<Self> {
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn remove(self) -> Result<()> {
        std::fs::remove_dir_all(&self.0)?;
        Ok(())
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Samples(Vec<Duration>);

impl Samples {
    fn time<T>(&mut self, record: bool, op: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let out = op();
        let elapsed = start.elapsed();
        if record {
            self.0.push(elapsed);
        }
        out
    }

    fn print(&mut self, label: &str) -> Result<()> {
        self.0.sort_unstable();
        let us = |p: usize| {
            let rank = (self.0.len() * p).div_ceil(100);
            self.0
                .get(rank.saturating_sub(1))
                .map(|d| d.as_secs_f64() * 1e6)
                .ok_or("no timings")
        };
        println!(
            "{label:<24} {:>3} {:>10.1} {:>10.1} {:>10.1}",
            self.0.len(),
            us(50)?,
            us(95)?,
            us(100)?
        );
        Ok(())
    }
}

#[derive(Default)]
struct Report {
    listing: Samples,
    cold: Samples,
    warm: Samples,
    overwrite: Samples,
}

/// Distinct, deterministic file content.
fn content(seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut bytes = Vec::with_capacity(SIZE);
    bytes.extend_from_slice(&seed.to_le_bytes());
    while bytes.len() < SIZE {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend_from_slice(&state.to_le_bytes());
    }
    bytes.truncate(SIZE);
    bytes
}

fn path(i: usize) -> String {
    format!("dir-{}/file-{i:03}", i % 8)
}

fn check(ok: bool, what: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(what.into()) }
}

fn sample(
    run: &Path,
    origin: &Path,
    manifest: &Manifest,
    expected: &[(String, Vec<u8>)],
    index: usize,
    record: bool,
    report: &mut Report,
) -> Result<()> {
    let dir = Owned::create(run.join(format!("sample-{index:02}")))?;
    let (cache, state_a, state_b) = (
        dir.0.join("cache"),
        dir.0.join("state-a"),
        dir.0.join("state-b"),
    );
    for path in [&cache, &state_a, &state_b] {
        std::fs::create_dir(path)?;
    }
    let (a_counts, b_counts) = (Counts::default(), Counts::default());
    let mut a = Workspace::create(
        &state_a,
        manifest.clone(),
        Cache::open(&cache)?,
        Some(a_counts.source(origin)?),
    )?;
    let b = Workspace::create(
        &state_b,
        manifest.clone(),
        Cache::open(&cache)?,
        Some(b_counts.source(origin)?),
    )?;
    check(
        a_counts.fetches() + b_counts.fetches() == 0,
        "setup downloaded content",
    )?;

    let listing = report.listing.time(record, || {
        let paths = a.paths();
        let sizes: std::io::Result<Vec<u64>> = paths.iter().map(|p| a.size(p)).collect();
        (paths, sizes)
    });
    let (paths, sizes) = listing;
    let sizes = sizes?;
    check(
        paths.len() == FILES
            && paths.iter().zip(expected).all(|(p, (e, _))| p == e)
            && sizes.iter().all(|&s| s == SIZE as u64),
        "listing returned wrong metadata",
    )?;
    check(a_counts.fetches() == 0, "listing downloaded content")?;

    let (target, original) = expected.get(index % FILES).ok_or("no target file")?;
    let cold = report.cold.time(record, || a.read(target))?;
    check(&cold == original, "cold read returned wrong bytes")?;
    check(a_counts.fetches() == 1, "cold read did not download once")?;

    let warm = report.warm.time(record, || b.read(target))?;
    check(&warm == original, "warm read returned wrong bytes")?;
    check(b_counts.fetches() == 0, "warm read downloaded content")?;

    let private = content(1_000_000 + index as u64);
    report
        .overwrite
        .time(record, || a.write(target, &private))?;
    check(
        a.read(target)? == private,
        "overwrite not visible to writer",
    )?;
    check(
        b.read(target)? == *original,
        "overwrite leaked to other agent",
    )?;
    check(
        b.edits().is_empty() && a.edits().len() == 1,
        "edit overlay is not private",
    )?;
    check(
        a_counts.fetches() == 1 && b_counts.fetches() == 0,
        "unexpected downloads after overwrite",
    )?;
    drop(a);

    let reopened = Workspace::open(
        &state_a,
        Cache::open(&cache)?,
        Some(a_counts.source(origin)?),
    )?;
    check(
        reopened.read(target)? == private && reopened.paths().len() == FILES,
        "overwrite did not survive reopen",
    )?;
    check(
        a_counts.fetches() == 1 && a_counts.manifests() + b_counts.manifests() == 0,
        "reopen downloaded content",
    )?;
    drop((reopened, b));
    dir.remove()
}

fn measure(parent: &Path) -> Result<()> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let run = Owned::create(parent.join(format!("mount-cost-{}-{nanos}", std::process::id())))?;
    let origin = Owned::create(run.0.join("origin"))?;
    let expected: Vec<(String, Vec<u8>)> =
        (0..FILES).map(|i| (path(i), content(i as u64))).collect();
    let snapshot = Snapshot::new(expected.iter().map(|(p, c)| (p, c)));
    let manifest = Directory::open(&origin.0)?.publish(&snapshot)?;
    check(
        manifest.tree == snapshot.tree_id() && manifest.files.len() == FILES,
        "published manifest does not match",
    )?;
    let mut sorted = expected.clone();
    sorted.sort_unstable_by(|x, y| x.0.cmp(&y.0));

    let mut report = Report::default();
    for index in 0..WARMUPS + SAMPLES {
        let record = index >= WARMUPS;
        sample(
            &run.0,
            &origin.0,
            &manifest,
            &sorted,
            index,
            record,
            &mut report,
        )?;
    }
    origin.remove()?;
    run.remove()?;

    println!(
        "{FILES} files of {SIZE} bytes, local origin directory, warm page cache. \
         {WARMUPS} warmups. Times in µs."
    );
    println!("Operation                  n        p50        p95        max");
    report.listing.print("List paths and sizes")?;
    report.cold.print("Read, empty cache")?;
    report.warm.print("Read, other agent warm")?;
    report.overwrite.print("First private write")?;
    Ok(())
}

fn main() -> Result<()> {
    if cfg!(debug_assertions) {
        return Err("run this measurement with --release".into());
    }
    let root = std::env::args_os()
        .nth(1)
        .unwrap_or_else(|| "scratch".into());
    let parent = Path::new(&root);
    std::fs::create_dir_all(parent)?;
    measure(parent)
}
