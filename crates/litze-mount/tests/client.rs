//! Exercise the public commands and, on opt-in Linux runs, the kernel.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

const BIN: &str = env!("CARGO_BIN_EXE_litze-mount");

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        Self::with_files(0)
    }

    fn with_files(count: u8) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("pin-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).unwrap();
        for name in ["store", "origin", "cache", "alice", "bob", "src", "a", "b"] {
            fs::create_dir(path.join(name)).unwrap();
        }
        let this = Self(path);
        fs::write(this.0.join("src/key"), "original").unwrap();
        fs::write(this.0.join("todo"), "queued").unwrap();
        fs::write(this.0.join("notes"), "notes").unwrap();
        let names: Vec<_> = (0..count).map(|id| format!("sample-{id}")).collect();
        for (id, name) in (0..count).zip(&names) {
            fs::write(this.0.join(name), [id; 4096]).unwrap();
        }
        let mut args = vec!["import", "store", "origin", "src/key", "todo", "notes"];
        args.extend(names.iter().map(String::as_str));
        let tree = this.ok(&args);
        for name in ["alice", "bob"] {
            this.ok(&["pin", name, "cache", "origin", tree.trim()]);
        }
        this
    }

    fn call(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.call(args);
        assert!(output.status.success(), "{args:?} {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn advance_origin(&self) {
        fs::write(self.0.join("src/key"), "from another snapshot").unwrap();
        self.ok(&["import", "store", "origin", "src/key"]);
    }
}

#[test]
fn pin_and_prefetch_share_verified_files_across_processes() {
    let p = Project::new();
    let listing = p.ok(&["status", "alice", "cache"]);
    assert!(listing.contains("missing src/key"));
    assert_eq!(fs::read_dir(p.0.join("cache")).unwrap().count(), 0);
    p.advance_origin();
    assert!(
        !p.call(&["cat", "alice", "cache", "-", "src/key"])
            .status
            .success()
    );
    p.ok(&["prefetch", "alice", "cache", "origin", "src/key"]);
    assert_eq!(p.ok(&["cat", "bob", "cache", "-", "src/key"]), "original");
    assert_eq!(fs::read_dir(p.0.join("cache")).unwrap().count(), 1);
    let blob = litze::BlobId::of(b"original").to_string();
    p.ok(&["evict", "cache", &blob]);
    assert!(
        !p.call(&["cat", "bob", "cache", "-", "src/key"])
            .status
            .success()
    );
    p.ok(&["prefetch", "bob", "cache", "origin"]);
    assert_eq!(p.ok(&["cat", "alice", "cache", "-", "src/key"]), "original");
    let tree = listing.split_whitespace().nth(1).unwrap();
    assert!(
        !p.call(&["pin", "bob", "cache", "origin", tree])
            .status
            .success()
    );
    assert!(
        !p.call(&["import", "store", "origin", "../notes"])
            .status
            .success()
    );
    assert!(
        !p.call(&["cat", "alice", "cache", "ssh://-bad/path", "todo"])
            .status
            .success()
    );
    assert!(
        !p.call(&["cat", "alice", "cache", "ssh://peer/bad path", "todo"])
            .status
            .success()
    );
    assert_eq!(p.ok(&["serve", "origin", "blob", &blob]), "original");
    let stored = p.0.join(format!("origin/blob-{blob}"));
    fs::remove_file(&stored).unwrap();
    fs::write(&stored, "tampered").unwrap();
    let corrupt = p.call(&["serve", "origin", "blob", &blob]);
    assert_eq!(corrupt.status.code(), Some(65), "{corrupt:?}");
    assert!(corrupt.stdout.is_empty(), "{corrupt:?}");
    fs::remove_dir_all(&p.0).unwrap();
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{BIN, Command, Project, fs};
    use litze::{View, compose};
    use litze_store::{Disk, Store};
    use std::{
        io::{ErrorKind, Read, Write},
        os::unix::fs::{FileExt, MetadataExt},
        path::{Path, PathBuf},
        process::Child,
        time::{Duration, Instant},
    };

    const DEADLINE: Duration = Duration::from_secs(10);

    /// A running `litze-mount mount` daemon. [`Mount::stop`] fails the test
    /// when unmounting or the daemon fails. Dropping a mount that was not
    /// stopped does the same, except while unwinding, when it only cleans up.
    struct Mount {
        dir: PathBuf,
        child: Option<Child>,
    }

    impl Mount {
        fn start(project: &Project, state: &str, origin: &str, dir: &str) -> Self {
            let child = Command::new(BIN)
                .current_dir(&project.0)
                .args(["mount", state, "cache", origin, dir])
                .spawn()
                .unwrap();
            let mut handle = Self {
                dir: project.0.join(dir),
                child: Some(child),
            };
            let start = Instant::now();
            while !handle.dir.join("src/key").is_file() {
                let child = handle.child.as_mut().unwrap();
                let exited = child.try_wait().unwrap();
                assert!(exited.is_none(), "mount exited early: {exited:?}");
                assert!(start.elapsed() < DEADLINE, "mount deadline");
                std::thread::sleep(Duration::from_millis(10));
            }
            handle
        }

        /// Unmounts and requires both the unmount and the daemon to succeed.
        fn stop(mut self) {
            if let Err(error) = self.unmount() {
                panic!("{error}");
            }
        }

        fn unmount(&mut self) -> Result<(), String> {
            let Some(mut child) = self.child.take() else {
                return Ok(());
            };
            let result = finish(&self.dir, &mut child);
            if result.is_err() {
                force_cleanup(&self.dir, &mut child);
            }
            result
        }
    }

    impl Drop for Mount {
        fn drop(&mut self) {
            if std::thread::panicking() {
                if let Some(mut child) = self.child.take() {
                    force_cleanup(&self.dir, &mut child);
                }
            } else if let Err(error) = self.unmount() {
                panic!("{error}");
            }
        }
    }

    fn finish(dir: &Path, child: &mut Child) -> Result<(), String> {
        let status = Command::new("fusermount3")
            .arg("-u")
            .arg(dir)
            .status()
            .map_err(|e| format!("fusermount3 -u {}: {e}", dir.display()))?;
        if !status.success() {
            return Err(format!("fusermount3 -u {} failed: {status}", dir.display()));
        }
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(exit)) if exit.success() => return Ok(()),
                Ok(Some(exit)) => {
                    return Err(format!("mount daemon for {} failed: {exit}", dir.display()));
                }
                Ok(None) if start.elapsed() < DEADLINE => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => {
                    return Err(format!("mount daemon for {} did not exit", dir.display()));
                }
                Err(e) => return Err(format!("waiting for mount daemon: {e}")),
            }
        }
    }

    /// Best effort: never panics, so it is safe while unwinding.
    fn force_cleanup(dir: &Path, child: &mut Child) {
        let unmounted = Command::new("fusermount3")
            .arg("-u")
            .arg(dir)
            .status()
            .is_ok_and(|s| s.success());
        if !unmounted {
            let _ = child.kill();
        }
        let _ = child.wait();
        if !unmounted {
            // A killed daemon leaves a disconnected mount behind.
            let _ = Command::new("fusermount3").arg("-uz").arg(dir).status();
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort_unstable();
        names
    }

    fn errno(path: &Path) -> Option<i32> {
        fs::read(path).unwrap_err().raw_os_error()
    }

    fn not_found(path: &Path) {
        assert_eq!(
            fs::metadata(path).unwrap_err().kind(),
            ErrorKind::NotFound,
            "stat {}",
            path.display()
        );
        assert_eq!(
            fs::read(path).unwrap_err().kind(),
            ErrorKind::NotFound,
            "read {}",
            path.display()
        );
    }

    const PINNED: [&str; 3] = ["notes", "src", "todo"];

    fn assert_pinned_listing(dir: &Path) {
        assert_eq!(names(dir), PINNED, "{}", dir.display());
        assert_eq!(names(&dir.join("src")), ["key"], "{}", dir.display());
    }

    #[test]
    #[ignore = "requires Linux FUSE and fusermount3"]
    fn kernel_mount_keeps_a_reviewers_older_checkpoint_during_collection() {
        let project = Project::new();
        let checkpoint = |bytes: &[u8]| {
            let mount = Mount::start(&project, "alice", "origin", "a");
            fs::write(mount.dir.join("src/key"), bytes).unwrap();
            mount.stop();
            project.ok(&["checkpoint", "alice", "cache", "store", "routing"])
        };
        let old = checkpoint(b"order_id");
        project.ok(&["hold", "bob", "cache", "store", old.trim()]);
        let reviewer = Mount::start(&project, "bob", "-", "b");
        let later = checkpoint(b"request_id");
        for id in [&old, &later] {
            project.ok(&["unhold", "alice", "cache", "store", id.trim()]);
        }
        let private = reviewer.dir.join("review");
        fs::write(&private, "keep order_id").unwrap();
        project.ok(&["gc", "store", "--apply", old.trim(), later.trim()]);
        let id = old.trim().parse().unwrap();
        {
            let store = Store::new(Disk::open(project.0.join("store")).unwrap());
            assert_eq!(store.rebuild().unwrap().revisions, [id]);
            let revision = store.revision(id).unwrap();
            let base = store.snapshot(revision.base_tree()).unwrap();
            let candidate = compose(&base, &[revision]).unwrap();
            assert_eq!(candidate.read("src/key"), Some(b"order_id".as_slice()));
        }
        assert_eq!(fs::read(&private).unwrap(), b"keep order_id");
        reviewer.stop();
        assert_eq!(project.ok(&["held", "bob", "cache", "store"]), old);
        project.ok(&["unhold", "bob", "cache", "store", old.trim()]);
        project.ok(&["gc", "store", "--apply", old.trim()]);
        let store = Store::new(Disk::open(project.0.join("store")).unwrap());
        assert!(store.rebuild().unwrap().revisions.is_empty(), "collected");
        fs::remove_dir_all(&project.0).unwrap();
    }

    #[test]
    #[ignore = "requires /dev/fuse and fusermount3"]
    fn kernel_mount_preserves_pins_edits_and_offline_errors() {
        let p = Project::new();
        let a = Mount::start(&p, "alice", "origin", "a");
        let b = Mount::start(&p, "bob", "origin", "b");
        assert!(!p.call(&["status", "alice", "cache"]).status.success());
        for mount in [&a, &b] {
            assert_pinned_listing(&mount.dir);
        }
        let path = a.dir.join("src/key");
        let theirs = b.dir.join("src/key");
        assert_eq!(fs::metadata(&path).unwrap().len(), 8);
        assert_eq!(fs::read_dir(p.0.join("cache")).unwrap().count(), 0);
        p.advance_origin();
        for mount in [&a, &b] {
            assert_pinned_listing(&mount.dir);
        }
        assert_eq!(fs::read(&path).unwrap(), b"original");
        fs::rename(p.0.join("origin"), p.0.join("away")).unwrap();
        assert_eq!(fs::read(&theirs).unwrap(), b"original");

        // Alice: editor save, then O_TRUNC rewrite, a new file and a delete.
        fs::write(a.dir.join("src/save"), "draft that gets truncated").unwrap();
        fs::rename(a.dir.join("src/save"), &path).unwrap();
        let mut file = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.write_all(b"private").unwrap();
        file.sync_all().unwrap();
        drop(file);
        fs::write(a.dir.join("new"), "local").unwrap();
        fs::remove_file(a.dir.join("todo")).unwrap();
        not_found(&a.dir.join("todo"));

        // Bob: an offset write and ftruncate on an open file.
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&theirs)
            .unwrap();
        file.write_all_at(b"XY", 1).unwrap();
        file.set_len(5).unwrap();
        file.sync_all().unwrap();
        assert_eq!(file.metadata().unwrap().len(), 5);
        drop(file);

        let check_private = |a: &Mount, b: &Mount| {
            assert_eq!(fs::read(a.dir.join("src/key")).unwrap(), b"private");
            assert_eq!(fs::read(b.dir.join("src/key")).unwrap(), b"oXYgi");
            assert_eq!(fs::read(a.dir.join("new")).unwrap(), b"local");
            assert_eq!(names(&a.dir), ["new", "notes", "src"]);
            assert_pinned_listing(&b.dir);
            not_found(&a.dir.join("todo"));
            not_found(&b.dir.join("new"));
            // Unavailable offline: listed with its size, but unreadable.
            assert_eq!(fs::metadata(b.dir.join("todo")).unwrap().len(), 6);
            assert_eq!(errno(&b.dir.join("todo")), Some(libc::ENETDOWN));
            assert_eq!(fs::metadata(a.dir.join("notes")).unwrap().len(), 5);
            assert_eq!(errno(&a.dir.join("notes")), Some(libc::ENETDOWN));
        };
        check_private(&a, &b);
        p.ok(&[
            "evict",
            "cache",
            &litze::BlobId::of(b"original").to_string(),
        ]);
        check_private(&a, &b);
        a.stop();
        b.stop();

        let a = Mount::start(&p, "alice", "-", "a");
        let b = Mount::start(&p, "bob", "-", "b");
        check_private(&a, &b);
        a.stop();
        b.stop();

        let store = Store::new(Disk::open(p.0.join("store")).unwrap());
        let saved = |agent: &str| {
            let id = p.ok(&["checkpoint", agent, "cache", "store", agent]);
            let revision = store.revision(id.trim().parse().unwrap()).unwrap();
            let base = store.snapshot(revision.base_tree()).unwrap();
            compose(&base, &[revision]).unwrap()
        };
        let alice = saved("alice");
        assert_eq!(alice.read_str("src/key"), Some("private"));
        assert_eq!(alice.read_str("new"), Some("local"));
        assert_eq!(alice.read_str("todo"), None);
        assert_eq!(alice.read_str("notes"), Some("notes"));
        let bob = saved("bob");
        assert_eq!(bob.read_str("src/key"), Some("oXYgi"));
        assert_eq!(bob.read_str("new"), None);
        assert_eq!(bob.read_str("todo"), Some("queued"));
        assert_eq!(fs::read_dir(p.0.join("a")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(p.0.join("b")).unwrap().count(), 0);
        fs::remove_dir_all(&p.0).unwrap();
    }

    #[test]
    #[ignore = "requires /dev/fuse and fusermount3"]
    fn kernel_mount_closes_a_detached_clean_reader() {
        use std::os::fd::IntoRawFd;
        let p = Project::new();
        let a = Mount::start(&p, "alice", "origin", "a");
        let path = a.dir.join("src/key");
        let mut reader = fs::File::open(&path).unwrap();
        let mut seen = Vec::new();
        reader.read_to_end(&mut seen).unwrap();
        assert_eq!(seen, b"original");
        fs::write(a.dir.join("src/save"), "replacement").unwrap();
        fs::rename(a.dir.join("src/save"), &path).unwrap();
        assert_eq!(nix::unistd::close(reader.into_raw_fd()), Ok(()));
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        a.stop();
        fs::remove_dir_all(&p.0).unwrap();
    }

    #[test]
    #[ignore = "requires /dev/fuse and fusermount3"]
    fn kernel_mount_reports_space_and_directory_links() {
        let p = Project::new();
        let a = Mount::start(&p, "alice", "origin", "a");
        let stats = nix::sys::statvfs::statvfs(&a.dir).unwrap();
        assert!(stats.blocks() > 0, "statvfs blocks");
        assert!(stats.blocks_free() > 0, "statvfs free blocks");
        assert!(stats.blocks_available() > 0, "statvfs available blocks");
        // The root holds the subdirectory src, so a leaf count of 2 would
        // let tools such as find skip it.
        assert_ne!(fs::metadata(&a.dir).unwrap().nlink(), 2, "root nlink");
        a.stop();
        fs::remove_dir_all(&p.0).unwrap();
    }

    #[test]
    #[ignore = "requires /dev/fuse and fusermount3"]
    fn kernel_mount_parallel_checkpoints_compose_on_the_pinned_base() {
        let p = Project::new();
        let a = Mount::start(&p, "alice", "origin", "a");
        let b = Mount::start(&p, "bob", "origin", "b");
        std::thread::scope(|scope| {
            for (file, offset, bytes) in [
                (a.dir.join("src/key"), 1, b"XYZ".as_slice()),
                (b.dir.join("todo"), 6, b"!".as_slice()),
            ] {
                scope.spawn(move || {
                    let handle = fs::OpenOptions::new().write(true).open(file).unwrap();
                    handle.write_all_at(bytes, offset).unwrap();
                    handle.sync_all().unwrap();
                });
            }
        });
        assert_eq!(fs::read(a.dir.join("todo")).unwrap(), b"queued");
        assert_eq!(fs::read(b.dir.join("src/key")).unwrap(), b"original");
        a.stop();
        b.stop();
        let store = Store::new(Disk::open(p.0.join("store")).unwrap());
        let changes = ["alice", "bob"].map(|agent| {
            let id = p.ok(&["checkpoint", agent, "cache", "store", agent]);
            store.revision(id.trim().parse().unwrap()).unwrap()
        });
        let [left, right] = &changes;
        let base = store.snapshot(left.base_tree()).unwrap();
        let result = compose(&base, &changes).unwrap();
        let reversed = compose(&base, &[right.clone(), left.clone()]).unwrap();
        assert_eq!(result.id(), reversed.id());
        assert_eq!(result.read_str("src/key"), Some("oXYZinal"));
        assert_eq!(result.read_str("todo"), Some("queued!"));
        assert_eq!(base.read_str("src/key"), Some("original"));
        assert_eq!(fs::read_dir(p.0.join("a")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(p.0.join("b")).unwrap().count(), 0);
        fs::remove_dir_all(&p.0).unwrap();
    }

    #[test]
    #[ignore = "release measurement requires /dev/fuse and fusermount3"]
    fn kernel_read_cost() -> std::io::Result<()> {
        if cfg!(debug_assertions) {
            return Err(std::io::Error::other(
                "use --release to measure mounted reads",
            ));
        }
        let p = Project::with_files(33);
        let a = Mount::start(&p, "alice", "origin", "a");
        let b = Mount::start(&p, "bob", "-", "b");
        let mut cold = Vec::new();
        let mut shared = Vec::new();
        for id in 0u8..33 {
            let name = format!("sample-{id}");
            let offline = b.dir.join(&name);
            assert_eq!(errno(&offline), Some(libc::ENETDOWN));
            for (file, series) in [(a.dir.join(&name), &mut cold), (offline, &mut shared)] {
                let start = Instant::now();
                let data = fs::read(file).unwrap();
                let elapsed = start.elapsed();
                assert_eq!(data, [id; 4096]);
                if id >= 3 {
                    series.push(elapsed);
                }
            }
        }
        for (label, mut series) in [("first", cold), ("shared", shared)] {
            series.sort_unstable();
            let us = |i: usize| series.get(i).unwrap().as_secs_f64() * 1e6;
            println!(
                "FUSE {label} n=30 (us) p50 {:.1} p95 {:.1} max {:.1}",
                us(14),
                us(28),
                us(29)
            );
        }
        a.stop();
        b.stop();
        assert_eq!(fs::read_dir(p.0.join("a")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(p.0.join("b")).unwrap().count(), 0);
        fs::remove_dir_all(p.0)
    }

    #[test]
    #[ignore = "requires /dev/fuse and fusermount3"]
    fn kernel_mount_failed_truncate_cannot_erase_the_original_on_unmount() {
        let p = Project::new();
        let a = Mount::start(&p, "alice", "origin", "a");
        let key = a.dir.join("src/key");
        assert_eq!(fs::read(&key).unwrap(), b"original");

        // Block creation of the first private blob, then lift the fault
        // before closing the mount. Shutdown must not retry a rejected edit.
        let blocker = p.0.join("alice/blobs");
        fs::write(&blocker, b"block creation").unwrap();
        let error = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&key)
            .unwrap_err();
        fs::remove_file(blocker).unwrap();
        assert_eq!(error.kind(), ErrorKind::NotADirectory);
        let visible = fs::read(&key).unwrap();
        a.stop();
        assert_eq!(p.ok(&["cat", "alice", "cache", "-", "src/key"]), "original");
        assert_eq!(visible, b"original");
        fs::remove_dir_all(&p.0).unwrap();
    }
}
