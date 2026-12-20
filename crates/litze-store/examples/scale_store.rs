//! Durable store costs on the shared 100,000-file tree.
//!
//! Run with `cargo run --locked --release -p litze-store --example scale_store`.
//! It takes no arguments and refuses debug builds. Each run owns a new
//! directory under the workspace `scratch/` and removes it on exit.
//!
//! 1. One `put_snapshot` of the base into a fresh `Disk` store.
//! 2. Five independent one-file revisions against that base, each in its own
//!    directory: `put_revision`, then `revision`, then `publish` after real
//!    checks ran on the composed candidate. Only these calls are timed.
//! 3. Five fresh handles on the final store: `Disk::open` plus `rebuild`.
//!
//! No warmup. Every sample is reported in nanoseconds, in run order. All
//! results are validated outside the timers: identities, exact stored data,
//! release evidence and the full rebuilt index.

#[path = "../../../examples/support/large.rs"]
mod large;
mod support;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use litze::{CandidateId, Check, RevisionId, TreeId, View, compose};
use litze_store::{Disk, Store};
use serde_json::json;
use support::ExampleDir;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Sizes of one measurement.
#[derive(Clone, Copy, Debug)]
struct Fixture {
    files: usize,
    revisions: usize,
    reopens: usize,
}

const FULL: Fixture = Fixture {
    files: large::FILES,
    revisions: 5,
    reopens: 5,
};

impl Fixture {
    /// Files between two edited files. At least one directory, so every
    /// revision edits a different directory.
    const fn stride(self) -> usize {
        self.files / self.revisions
    }

    /// File edited by revision `k`.
    const fn edited(self, k: usize) -> usize {
        k * self.stride() + 1
    }

    /// A file no revision touches.
    const fn unchanged(self) -> usize {
        self.stride() / 2
    }
}

/// New content for revision `k`, distinct from every base blob.
fn replacement(fx: Fixture, k: usize) -> Vec<u8> {
    let base = large::content(fx.edited(k));
    let mut bytes = format!("revision-{k}:").into_bytes();
    bytes.extend_from_slice(base.get(..base.len() - bytes.len()).unwrap_or_default());
    bytes
}

fn nanos(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

fn timed<T, E>(
    samples: &mut Vec<u64>,
    op: impl FnOnce() -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    let start = Instant::now();
    let result = std::hint::black_box(op());
    samples.push(nanos(start));
    result
}

#[derive(Debug, Default)]
struct Samples {
    put_snapshot: Vec<u64>,
    put_revision: Vec<u64>,
    revision: Vec<u64>,
    publish: Vec<u64>,
    reopen_rebuild: Vec<u64>,
}

#[derive(Debug)]
struct Records {
    logical_bytes: u64,
    total: usize,
    trees: usize,
    revisions: usize,
    releases: usize,
}

#[derive(Debug)]
struct Report {
    tree: TreeId,
    revisions: Vec<RevisionId>,
    releases: Vec<CandidateId>,
    disk: Records,
    samples: Samples,
}

/// Name and length of every record. Fails on anything but regular files
/// named `<kind>-<hex>`, so a leftover stage or pin is caught.
fn inventory(path: &Path) -> Result<Records> {
    let mut disk = Records {
        logical_bytes: 0,
        total: 0,
        trees: 0,
        revisions: 0,
        releases: 0,
    };
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "non UTF-8 record name")?;
        if !meta.is_file() {
            return Err(format!("unexpected entry {name}").into());
        }
        let counter = match name.split_once('-').map(|(kind, _)| kind) {
            Some("tree") => &mut disk.trees,
            Some("revision") => &mut disk.revisions,
            Some("release") => &mut disk.releases,
            _ => return Err(format!("unexpected record {name}").into()),
        };
        *counter += 1;
        disk.total += 1;
        disk.logical_bytes += meta.len();
    }
    Ok(disk)
}

/// The edited path holds the revision's bytes.
fn edit_check(path: String, bytes: Vec<u8>) -> Check {
    Check::new("edited file", move |view| {
        if view.read(&path) == Some(bytes.as_slice()) {
            Ok(())
        } else {
            Err(format!("{path}: missing edit"))
        }
    })
}

fn untouched_check(fx: Fixture) -> Check {
    let index = fx.unchanged();
    let path = large::path(index);
    let bytes = large::content(index);
    Check::new("untouched file and count", move |view| {
        if view.read(&path) != Some(bytes.as_slice()) {
            return Err(format!("{path}: base content changed"));
        }
        let count = view.paths().len();
        if count == fx.files {
            Ok(())
        } else {
            Err(format!("expected {} files, found {count}", fx.files))
        }
    })
}

/// Stores, reloads and publishes one-file revision `k` against `tree`.
fn revise(
    fx: Fixture,
    store: &mut Store<Disk>,
    base: &litze::Snapshot,
    tree: TreeId,
    k: usize,
    untouched: &Check,
    samples: &mut Samples,
) -> Result<(RevisionId, CandidateId)> {
    let index = fx.edited(k);
    let file = large::path(index);
    let bytes = replacement(fx, k);
    if large::content(index) == bytes {
        return Err("replacement equals the base content".into());
    }
    let mut workspace = base.fork(format!("agent-{k}"));
    workspace.write(&file, &bytes);
    let change = workspace.change();

    let id = timed(&mut samples.put_revision, || store.put_revision(&change))?;
    if id != change.revision_id() {
        return Err("put_revision returned the wrong ID".into());
    }
    let restored = timed(&mut samples.revision, || store.revision(id))?;
    if restored != change {
        return Err("loaded revision differs from the stored change".into());
    }

    let candidate = compose(base, std::slice::from_ref(&change))?;
    let edited = edit_check(file.clone(), bytes.clone());
    let checked = candidate.check(&[&edited, untouched]);
    if !checked.verdict().passed() {
        return Err("checks failed on the candidate".into());
    }
    let release = timed(&mut samples.publish, || {
        store.publish(&checked, tree, &[id], &[])
    })?;
    if release.candidate != candidate.id()
        || release.evidence != checked.evidence_id()
        || release.base != tree
        || release.revisions != [id]
        || !release.decisions.is_empty()
        || release.checks != ["edited file", "untouched file and count"]
    {
        return Err("release does not record the checked candidate".into());
    }
    // Check the durable records through a separate handle, outside the timer.
    let reopened = Store::new(Disk::open(store.backend_mut().path())?);
    let (stored, files) = reopened.restore(release.candidate)?;
    if stored != release
        || files.tree_id() != release.tree
        || files.len() != fx.files
        || files.read(&file) != Some(bytes.as_slice())
        || files.read(&large::path(fx.unchanged()))
            != Some(large::content(fx.unchanged()).as_slice())
    {
        return Err("restored release differs from the publication".into());
    }
    Ok((id, release.candidate))
}

fn run(fx: Fixture, parent: &Path) -> Result<Report> {
    if fx.revisions == 0 || fx.stride() < 1000 || fx.files > large::FILES {
        return Err("revisions must edit distinct directories of the fixture".into());
    }
    let base = large::snapshot(fx.files);
    if base.len() != fx.files {
        return Err("fixture built the wrong number of files".into());
    }
    fs::create_dir_all(parent)?;
    let directory = ExampleDir::create(parent)?;
    let mut samples = Samples::default();
    let mut store = directory.open()?;
    let path = store.backend_mut().path().to_path_buf();

    let tree = timed(&mut samples.put_snapshot, || store.put_snapshot(&base))?;
    if tree != base.tree_id() {
        return Err("put_snapshot returned the wrong tree".into());
    }
    if store.snapshot(tree)? != base {
        return Err("stored snapshot differs from the base".into());
    }

    let untouched = untouched_check(fx);
    let mut revisions = Vec::with_capacity(fx.revisions);
    let mut releases = Vec::with_capacity(fx.revisions);
    for k in 0..fx.revisions {
        let (id, candidate) = revise(fx, &mut store, &base, tree, k, &untouched, &mut samples)?;
        revisions.push(id);
        releases.push(candidate);
    }
    drop(store);

    revisions.sort_unstable();
    releases.sort_unstable();
    if revisions.windows(2).any(|w| matches!(w, [a, b] if a == b))
        || releases.windows(2).any(|w| matches!(w, [a, b] if a == b))
    {
        return Err("revisions or releases are not distinct".into());
    }
    for _ in 0..fx.reopens {
        let index = timed(&mut samples.reopen_rebuild, || -> Result<_> {
            Ok(Store::new(Disk::open(&path)?).rebuild()?)
        })?;
        if index.snapshots != [tree]
            || index.revisions != revisions
            || index.releases != releases
            || !index.decisions.is_empty()
        {
            return Err("rebuilt index differs from the stored records".into());
        }
    }

    let disk = inventory(&path)?;
    if disk.trees != 1 || disk.revisions != fx.revisions || disk.releases != fx.revisions {
        return Err("store holds unexpected records".into());
    }
    drop(directory);
    if path.try_exists()? {
        return Err("temporary store was not removed".into());
    }
    Ok(Report {
        tree,
        revisions,
        releases,
        disk,
        samples,
    })
}

fn report_json(fx: Fixture, report: &Report) -> serde_json::Value {
    json!({
        "workload": "scale_store",
        "tree_id": report.tree.to_string(),
        "revision_ids": report.revisions.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "release_ids": report.releases.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "counts": {
            "files": fx.files,
            "file_bytes": large::content(0).len(),
            "distinct_blobs": fx.files.min(1000),
            "revisions": fx.revisions,
            "releases": fx.revisions,
            "reopens": fx.reopens,
        },
        "disk": {
            "logical_bytes": report.disk.logical_bytes,
            "records": report.disk.total,
            "tree_records": report.disk.trees,
            "revision_records": report.disk.revisions,
            "release_records": report.disk.releases,
        },
        "ns": {
            "put_snapshot": report.samples.put_snapshot,
            "put_revision": report.samples.put_revision,
            "revision": report.samples.revision,
            "publish": report.samples.publish,
            "reopen_rebuild": report.samples.reopen_rebuild,
        },
    })
}

fn scratch() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scratch")
}

fn main() -> ExitCode {
    if std::env::args_os().len() > 1 {
        eprintln!("scale_store takes no arguments");
        return ExitCode::FAILURE;
    }
    if cfg!(debug_assertions) {
        eprintln!("scale_store: debug build refused; use --release");
        return ExitCode::FAILURE;
    }
    match run(FULL, &scratch()) {
        Ok(report) => {
            println!("{}", report_json(FULL, &report));
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("scale_store failed: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Fixture = Fixture {
        files: 5_000,
        revisions: 5,
        reopens: 2,
    };

    /// A private parent for one test, removed afterwards.
    fn parent(name: &str) -> Result<PathBuf> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        Ok(scratch().join(format!("scale-store-{name}-{}-{now}", std::process::id())))
    }

    #[test]
    fn fixture_has_the_agreed_shape() {
        assert_eq!(large::FILES, 100_000);
        assert_eq!(large::path(0), "d000/f000.dat");
        assert_eq!(large::path(12_345), "d012/f345.dat");
        assert_eq!(large::path(large::FILES - 1), "d099/f999.dat");
        let mut blobs: Vec<Vec<u8>> = (0..1000).map(large::content).collect();
        for blob in &blobs {
            assert_eq!(blob.len(), 1024);
            assert!(
                blob.iter()
                    .all(|&b| (0x20..0x7f).contains(&b) && b != b'"' && b != b'\\')
            );
        }
        assert_eq!(large::content(7), large::content(5_007));
        blobs.sort_unstable();
        blobs.dedup();
        assert_eq!(blobs.len(), 1000);
        let json = serde_json::to_string(&String::from_utf8(large::content(3)).unwrap_or_default());
        assert_eq!(json.map(|s| s.len()).ok(), Some(1026));
    }

    #[test]
    fn revisions_edit_distinct_directories() {
        for fx in [FULL, SMALL] {
            let mut dirs: Vec<String> = (0..fx.revisions)
                .map(|k| {
                    large::path(fx.edited(k))
                        .split_once('/')
                        .map(|(d, _)| d.to_owned())
                        .unwrap_or_default()
                })
                .collect();
            dirs.dedup();
            assert_eq!(dirs.len(), fx.revisions);
            assert!((0..fx.revisions).all(|k| fx.edited(k) != fx.unchanged()));
            assert!((0..fx.revisions).all(|k| replacement(fx, k).len() == 1024));
        }
    }

    #[test]
    fn small_run_validates_and_cleans_up() -> Result<()> {
        let parent = parent("run")?;
        let first = run(SMALL, &parent);
        let leftovers = fs::read_dir(&parent)?.count();
        fs::remove_dir(&parent)?;
        let first = first?;
        assert_eq!(leftovers, 0);
        assert_eq!(first.tree, large::snapshot(SMALL.files).tree_id());
        assert_eq!(first.revisions.len(), SMALL.revisions);
        assert_eq!(first.disk.total, 1 + 2 * SMALL.revisions);
        assert!(first.disk.logical_bytes > 0);
        let json = report_json(SMALL, &first);
        assert_eq!(json.get("workload"), Some(&json!("scale_store")));
        for (op, n) in [
            ("put_snapshot", 1),
            ("put_revision", SMALL.revisions),
            ("revision", SMALL.revisions),
            ("publish", SMALL.revisions),
            ("reopen_rebuild", SMALL.reopens),
        ] {
            let samples = json
                .pointer(&format!("/ns/{op}"))
                .and_then(|v| v.as_array());
            assert_eq!(samples.map(Vec::len), Some(n), "{op}");
        }
        let line = serde_json::to_string(&json)?;
        assert!(!line.contains('\n') && !line.contains(&*parent.to_string_lossy()));
        Ok(())
    }

    #[test]
    fn invalid_fixtures_are_refused() {
        let parent = scratch().join("never-created");
        let crowded = Fixture {
            files: 2_000,
            revisions: 5,
            reopens: 1,
        };
        assert!(run(crowded, &parent).is_err());
        assert!(!parent.exists());
    }
}
