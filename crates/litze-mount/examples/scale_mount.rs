//! Measure 100,000 files through real Linux FUSE mounts of the `litze-mount`
//! command. Build both in release mode first, then run without arguments:
//!
//! ```text
//! cargo build --release --locked -p litze-mount --bin litze-mount --example scale_mount
//! target/release/examples/scale_mount
//! ```
//!
//! One run publishes the shared fixture to a local origin, pins two private
//! workspaces on one empty shared cache, mounts A online and B offline, lists
//! every file through the kernel, reads distinct files as cache misses on A
//! and the same files as offline hits on B, then makes private in-place edits
//! on A and checks them after an offline remount. It prints one JSON line of
//! raw nanosecond samples. There are no warmups. Other platforms only report
//! that the measurement is unsupported.

// Off Linux only the argument check and the portable tests remain.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

#[path = "../../../examples/support/large.rs"]
mod large;

#[cfg(target_os = "linux")]
#[path = "scale_mount/daemon.rs"]
mod daemon;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Files per fixture directory and distinct blobs in the fixture.
const PER_DIR: usize = 1000;
/// Gap between the blobs of consecutive samples.
const BLOB_STEP: usize = 7;
/// A file whose blob no sample uses, since no sample blob is 1.
const UNTOUCHED: usize = 1;

/// The shape of one run.
#[derive(Debug, Clone, Copy)]
struct Plan {
    files: usize,
    samples: usize,
    edits: usize,
}

impl Plan {
    const FULL: Self = Self {
        files: large::FILES,
        samples: 30,
        edits: 5,
    };

    fn dirs(self) -> usize {
        self.files / PER_DIR
    }

    fn check(self) -> Result<()> {
        let ok = self.files % PER_DIR == 0
            && self.dirs() >= self.samples.max(2)
            && self.samples * BLOB_STEP < PER_DIR
            && (1..=self.samples).contains(&self.edits);
        if ok {
            Ok(())
        } else {
            Err(format!("unsupported plan {self:?}").into())
        }
    }

    /// Sample `k`: its own directory, spread over the tree, and its own blob.
    fn sample(self, k: usize) -> usize {
        k * self.dirs() / self.samples * PER_DIR + k * BLOB_STEP
    }

    fn samples(self) -> Vec<usize> {
        (0..self.samples).map(|k| self.sample(k)).collect()
    }

    /// Another file with the same blob as `i`, in the next directory.
    fn twin(self, i: usize) -> usize {
        (i + PER_DIR) % self.files
    }
}

/// Replacement content for edit `k`, the same length as a fixture file and
/// never equal to one, since fixture files start with three digits.
fn edited(k: usize) -> Vec<u8> {
    let mut bytes = format!("edit {k:02}:").into_bytes();
    bytes.resize(large::content(0).len(), b'#');
    bytes
}

fn ns(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
}

fn check(ok: bool, what: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(what.into()) }
}

/// The measurement takes no arguments.
fn refuse(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    check(args.nth(1).is_none(), "scale_mount takes no arguments")
}

/// The `litze-mount` binary built next to this example's directory.
fn cli_beside(exe: &Path) -> Result<PathBuf> {
    let examples = exe.parent().ok_or("example has no directory")?;
    check(
        examples.file_name().is_some_and(|n| n == "examples"),
        "run the built example from its target examples directory",
    )?;
    let profile = examples.parent().ok_or("examples has no parent")?;
    Ok(profile.join(format!("litze-mount{}", std::env::consts::EXE_SUFFIX)))
}

/// Raw samples and counts of one run.
#[derive(Default)]
struct Report {
    tree: String,
    counts: serde_json::Map<String, Value>,
    samples: serde_json::Map<String, Value>,
}

impl Report {
    fn count(&mut self, name: &str, value: usize) {
        self.counts.insert(name.into(), json!(value));
    }

    fn one(&mut self, name: &str, elapsed: Duration) {
        self.series(name, &[elapsed]);
    }

    fn series(&mut self, name: &str, elapsed: &[Duration]) {
        let values: Vec<u64> = elapsed.iter().copied().map(ns).collect();
        self.samples.insert(name.into(), json!(values));
    }

    fn json(&self) -> Value {
        json!({
            "workload": "scale_mount",
            "tree_id": self.tree,
            "warmups": 0,
            "counts": self.counts,
            "samples_ns": self.samples,
        })
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeSet;
    use std::ffi::OsStr;
    use std::fs;
    use std::os::fd::IntoRawFd;
    use std::os::unix::fs::FileExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use litze::BlobId;
    use litze_mount::Directory;

    use super::daemon::{self, Mount, Run};
    use super::{Plan, Report, Result, UNTOUCHED, check, edited, large};

    const PIN_DEADLINE: Duration = Duration::from_secs(120);

    fn timed<T>(op: impl FnOnce() -> Result<T>) -> Result<(T, Duration)> {
        let start = Instant::now();
        let out = op()?;
        Ok((out, start.elapsed()))
    }

    /// Every file below `root`, as sorted relative paths, and the number of
    /// directories, read through the kernel.
    fn walk(root: &Path) -> Result<(Vec<String>, usize)> {
        let mut files = Vec::new();
        let mut dirs = 0;
        let mut pending = vec![(root.to_path_buf(), String::new())];
        while let Some((dir, prefix)) = pending.pop() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| "non UTF-8 name")?;
                let relative = format!("{prefix}{name}");
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    dirs += 1;
                    pending.push((entry.path(), format!("{relative}/")));
                } else if kind.is_file() {
                    files.push(relative);
                } else {
                    return Err("unexpected file type".into());
                }
            }
        }
        files.sort_unstable();
        Ok((files, dirs))
    }

    /// The exact file names in the shared cache.
    fn cached(cache: &Path) -> Result<BTreeSet<String>> {
        fs::read_dir(cache)?
            .map(|entry| {
                entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| "non UTF-8 cache name".into())
            })
            .collect()
    }

    fn cache_names(indices: &[usize]) -> BTreeSet<String> {
        indices
            .iter()
            .map(|&i| format!("cached-{}", BlobId::of(&large::content(i))))
            .collect()
    }

    /// Overwrites file `i` in place, syncs it and checks the close.
    fn edit(dir: &Path, i: usize, bytes: &[u8]) -> Result<()> {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join(large::path(i)))?;
        file.write_all_at(bytes, 0)?;
        file.sync_all()?;
        nix::unistd::close(file.into_raw_fd())?;
        Ok(())
    }

    fn read(dir: &Path, i: usize) -> Result<Vec<u8>> {
        Ok(fs::read(dir.join(large::path(i)))?)
    }

    struct Layout {
        origin: PathBuf,
        cache: PathBuf,
        state_a: PathBuf,
        state_b: PathBuf,
        a: PathBuf,
        b: PathBuf,
    }

    impl Layout {
        fn mount(&self, cli: &Path, online: bool, first: bool) -> Result<(Mount, Duration)> {
            let (state, dir) = if first {
                (&self.state_a, &self.a)
            } else {
                (&self.state_b, &self.b)
            };
            let origin = if online {
                self.origin.as_os_str()
            } else {
                OsStr::new("-")
            };
            Mount::start(cli, state, &self.cache, origin, dir)
        }
    }

    /// Runs one measurement inside a fresh directory below `parent`.
    pub fn measure(plan: Plan, cli: &Path, parent: &Path) -> Result<Report> {
        plan.check()?;
        check(cli.is_file(), "build the litze-mount binary first")?;
        let mut run = Run::create(parent)?;
        let layout = Layout {
            origin: run.dir("origin")?,
            cache: run.dir("cache")?,
            state_a: run.dir("state-a")?,
            state_b: run.dir("state-b")?,
            a: run.mountpoint("a")?,
            b: run.mountpoint("b")?,
        };
        let report = scenario(plan, cli, &layout)?;
        run.remove()?;
        Ok(report)
    }

    #[allow(clippy::too_many_lines)]
    fn scenario(plan: Plan, cli: &Path, at: &Layout) -> Result<Report> {
        let mut report = Report::default();
        let samples = plan.samples();
        let expected: Vec<String> = (0..plan.files).map(large::path).collect();

        let (snapshot, elapsed) = timed(|| Ok(large::snapshot(plan.files)))?;
        report.one("snapshot", elapsed);
        let tree = snapshot.tree_id();
        let (manifest, elapsed) = timed(|| Ok(Directory::open(&at.origin)?.publish(&snapshot)?))?;
        report.one("publish", elapsed);
        drop(snapshot);
        let blobs: BTreeSet<BlobId> = manifest.files.values().map(|e| e.blob).collect();
        check(
            manifest.tree == tree
                && manifest.files.len() == plan.files
                && blobs.len() == super::PER_DIR,
            "published manifest does not match",
        )?;
        report.tree = tree.to_string();
        report.count("files", plan.files);
        report.count("distinct_blobs", blobs.len());
        drop((manifest, blobs));

        let tree_arg = tree.to_string();
        for (name, state) in [("pin_a", &at.state_a), ("pin_b", &at.state_b)] {
            let args = [
                OsStr::new("pin"),
                state.as_os_str(),
                at.cache.as_os_str(),
                at.origin.as_os_str(),
                OsStr::new(&tree_arg),
            ];
            let (out, elapsed) = timed(|| daemon::output(cli, &args, PIN_DEADLINE))?;
            check(
                out == format!("Pinned {tree}\n"),
                "pin printed the wrong tree",
            )?;
            report.one(name, elapsed);
        }
        check(cached(&at.cache)?.is_empty(), "pinning downloaded content")?;

        let (a, elapsed) = at.mount(cli, true, true)?;
        report.one("mount_a", elapsed);
        let (b, elapsed) = at.mount(cli, false, false)?;
        report.one("mount_b", elapsed);

        for (name, mount) in [("list_a", &a), ("list_b", &b)] {
            let ((files, dirs), elapsed) = timed(|| walk(mount.dir()))?;
            check(files == expected, "kernel listing differs from the tree")?;
            check(dirs == plan.dirs(), "kernel listing has wrong directories")?;
            report.one(name, elapsed);
            report.count(&format!("{name}_files"), files.len());
            report.count(&format!("{name}_dirs"), dirs);
        }
        check(cached(&at.cache)?.is_empty(), "listing downloaded content")?;
        drop(expected);

        let offline = std::fs::read(b.dir().join(large::path(UNTOUCHED)));
        check(
            offline.is_err_and(|e| e.raw_os_error() == Some(libc::ENETDOWN)),
            "offline miss did not report ENETDOWN",
        )?;

        let mut misses = Vec::with_capacity(samples.len());
        for (k, &i) in samples.iter().enumerate() {
            let (bytes, elapsed) = timed(|| read(a.dir(), i))?;
            check(bytes == large::content(i), "miss returned wrong bytes")?;
            check(cached(&at.cache)?.len() == k + 1, "miss did not cache once")?;
            misses.push(elapsed);
        }
        report.series("miss_a", &misses);
        let expected_cache = cache_names(&samples);
        check(
            cached(&at.cache)? == expected_cache,
            "cache holds wrong files",
        )?;

        let mut hits = Vec::with_capacity(samples.len());
        for &i in &samples {
            let (bytes, elapsed) = timed(|| read(b.dir(), i))?;
            check(
                bytes == large::content(i),
                "offline hit returned wrong bytes",
            )?;
            hits.push(elapsed);
        }
        report.series("hit_b", &hits);
        check(
            cached(&at.cache)? == expected_cache,
            "offline hits changed cache",
        )?;

        let targets = samples.get(..plan.edits).ok_or("too few samples")?;
        let mut edits = Vec::with_capacity(targets.len());
        for (k, &i) in targets.iter().enumerate() {
            let bytes = edited(k);
            let ((), elapsed) = timed(|| edit(a.dir(), i, &bytes))?;
            edits.push(elapsed);
        }
        report.series("edit_a", &edits);
        for (k, &i) in targets.iter().enumerate() {
            check(read(a.dir(), i)? == edited(k), "edit not visible on A")?;
            check(read(b.dir(), i)? == large::content(i), "edit leaked to B")?;
            let twin = plan.twin(i);
            check(
                read(a.dir(), twin)? == large::content(twin),
                "edit changed a file with the same blob",
            )?;
        }
        check(cached(&at.cache)? == expected_cache, "edits changed cache")?;

        let ((), elapsed) = timed(|| a.stop())?;
        report.one("unmount_a", elapsed);
        let ((), elapsed) = timed(|| b.stop())?;
        report.one("unmount_b", elapsed);
        daemon::idle(&at.a)?;
        daemon::idle(&at.b)?;

        let (a, elapsed) = at.mount(cli, false, true)?;
        report.one("remount_a", elapsed);
        let (b, elapsed) = at.mount(cli, false, false)?;
        report.one("remount_b", elapsed);
        for (k, &i) in targets.iter().enumerate() {
            check(read(a.dir(), i)? == edited(k), "edit lost on reopen")?;
            check(
                read(b.dir(), i)? == large::content(i),
                "B changed on reopen",
            )?;
            let twin = plan.twin(i);
            check(
                read(a.dir(), twin)? == large::content(twin),
                "twin changed on reopen",
            )?;
        }
        a.stop()?;
        b.stop()?;
        daemon::idle(&at.a)?;
        daemon::idle(&at.b)?;
        check(cached(&at.cache)? == expected_cache, "reopen changed cache")?;

        report.count("misses", misses.len());
        report.count("hits", hits.len());
        report.count("edits", edits.len());
        report.count("cache_files", expected_cache.len());
        Ok(report)
    }
}

#[cfg(target_os = "linux")]
fn main() -> Result<()> {
    refuse(std::env::args_os())?;
    check(
        !cfg!(debug_assertions),
        "build and run this measurement with --release",
    )?;
    let cli = cli_beside(&std::env::current_exe()?)?;
    let report = linux::measure(Plan::FULL, &cli, Path::new("scratch"))?;
    println!("{}", serde_json::to_string(&report.json())?);
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<()> {
    refuse(std::env::args_os())?;
    Err("scale_mount needs Linux FUSE; this platform is unsupported".into())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing
    )]

    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn full_plan_spreads_distinct_samples() {
        let plan = Plan::FULL;
        plan.check().unwrap();
        let samples = plan.samples();
        assert_eq!(samples.len(), 30);
        let dirs: BTreeSet<usize> = samples.iter().map(|i| i / PER_DIR).collect();
        let blobs: BTreeSet<usize> = samples.iter().map(|i| i % PER_DIR).collect();
        assert_eq!((dirs.len(), blobs.len()), (30, 30));
        assert_eq!(dirs.first(), Some(&0));
        assert!(dirs.last().unwrap() >= &90, "{dirs:?}");
        assert!(samples.iter().all(|&i| i < plan.files));
        assert!(!blobs.contains(&(UNTOUCHED % PER_DIR)));
        for &i in &samples {
            let twin = plan.twin(i);
            assert_ne!(twin, i);
            assert!(!samples.contains(&twin));
            assert_eq!(large::content(twin), large::content(i));
        }
    }

    #[test]
    fn plans_reject_unsupported_shapes() {
        for plan in [
            Plan {
                files: 1500,
                samples: 1,
                edits: 1,
            },
            Plan {
                files: 3000,
                samples: 5,
                edits: 1,
            },
            Plan {
                files: 5000,
                samples: 5,
                edits: 0,
            },
            Plan {
                files: 5000,
                samples: 5,
                edits: 6,
            },
            Plan {
                files: 200_000,
                samples: 150,
                edits: 1,
            },
        ] {
            assert!(plan.check().is_err(), "{plan:?}");
        }
        Plan {
            files: 5000,
            samples: 5,
            edits: 2,
        }
        .check()
        .unwrap();
    }

    #[test]
    fn edits_are_distinct_full_length_and_not_fixture_content() {
        let length = large::content(0).len();
        let edits: BTreeSet<Vec<u8>> = (0..5).map(edited).collect();
        assert_eq!(edits.len(), 5);
        for bytes in &edits {
            assert_eq!(bytes.len(), length);
            assert!((0..PER_DIR).all(|i| &large::content(i) != bytes));
        }
    }

    #[test]
    fn refuses_arguments() {
        let args = |list: &[&str]| list.iter().map(Into::into).collect::<Vec<_>>().into_iter();
        refuse(args(&["scale_mount"])).unwrap();
        assert!(refuse(args(&["scale_mount", "scratch"])).is_err());
    }

    #[test]
    fn finds_the_cli_beside_the_examples_directory() {
        let cli = cli_beside(Path::new("/t/release/examples/scale_mount")).unwrap();
        assert_eq!(cli, Path::new("/t/release/litze-mount"));
        assert!(cli_beside(Path::new("/t/release/scale_mount")).is_err());
    }

    #[test]
    fn report_is_one_line_without_paths() {
        let mut report = Report {
            tree: "ab".repeat(32),
            ..Report::default()
        };
        report.count("files", 3);
        report.one("publish", Duration::from_nanos(7));
        report.series(
            "miss_a",
            &[Duration::from_nanos(1), Duration::from_nanos(2)],
        );
        let line = serde_json::to_string(&report.json()).unwrap();
        assert!(!line.contains('\n') && !line.contains('/'), "{line}");
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["workload"], "scale_mount");
        assert_eq!(value["warmups"], 0);
        assert_eq!(value["counts"]["files"], 3);
        assert_eq!(value["samples_ns"]["publish"], json!([7]));
        assert_eq!(value["samples_ns"]["miss_a"], json!([1, 2]));
    }

    /// A reduced end-to-end run through the kernel. Build the debug binary
    /// first with `cargo build -p litze-mount --bin litze-mount`, or name
    /// another build in `LITZE_MOUNT_BIN`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires /dev/fuse, fusermount3 and a built litze-mount binary"]
    fn reduced_kernel_run_checks_listing_reads_and_edits() {
        let plan = Plan {
            files: 5000,
            samples: 5,
            edits: 2,
        };
        // Test harnesses live in Cargo's build directory, not beside the CLI.
        let cli = std::env::var_os("LITZE_MOUNT_BIN").map_or_else(
            || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/litze-mount"),
            PathBuf::from,
        );
        let report = linux::measure(plan, &cli, &std::env::temp_dir()).unwrap();
        let value = report.json();
        assert_eq!(value["counts"]["list_a_files"], 5000);
        assert_eq!(value["counts"]["list_b_dirs"], 5);
        assert_eq!(value["counts"]["distinct_blobs"], 1000);
        assert_eq!(value["counts"]["cache_files"], 5);
        assert_eq!(value["samples_ns"]["miss_a"].as_array().unwrap().len(), 5);
        assert_eq!(value["samples_ns"]["hit_b"].as_array().unwrap().len(), 5);
        assert_eq!(value["samples_ns"]["edit_a"].as_array().unwrap().len(), 2);
        assert_eq!(
            value["samples_ns"]["remount_a"].as_array().unwrap().len(),
            1
        );
    }
}
