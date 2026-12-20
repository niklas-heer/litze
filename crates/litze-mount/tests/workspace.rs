//! Pinned workspaces: reads, private edits, persistence, locking and
//! checkpoints.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use litze::{BlobId, Snapshot, TreeId, View as _};
use litze_mount::{Cache, Directory, Manifest, Source, Workspace};

/// A fresh, empty directory for one test.
fn fresh(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("workspace-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok();
    dir
}

struct Setup {
    root: PathBuf,
    base: Snapshot,
    manifest: Manifest,
    cache: Cache,
}

impl Setup {
    fn new(name: &str) -> io::Result<Self> {
        let root = fresh(name);
        for dir in ["origin", "cache", "state"] {
            std::fs::create_dir(root.join(dir))?;
        }
        let base = Snapshot::new([
            ("README.md", "hello\n"),
            ("src/main.rs", "fn main() {}\n"),
            ("src/lib/mod.rs", "pub mod a;\n"),
        ]);
        let manifest = Directory::open(&root.join("origin"))?.publish(&base)?;
        let cache = Cache::open(&root.join("cache"))?;
        Ok(Self {
            root,
            base,
            manifest,
            cache,
        })
    }

    fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    fn origin(&self) -> io::Result<Box<dyn Source>> {
        Ok(Box::new(Directory::open(&self.root.join("origin"))?))
    }

    fn create(&self) -> io::Result<Workspace> {
        Workspace::create(
            &self.state(),
            self.manifest.clone(),
            self.cache.clone(),
            Some(self.origin()?),
        )
    }

    fn open(&self, online: bool) -> io::Result<Workspace> {
        let source = if online { Some(self.origin()?) } else { None };
        Workspace::open(&self.state(), self.cache.clone(), source)
    }
}

fn kind<T>(result: io::Result<T>) -> Option<ErrorKind> {
    result.err().map(|error| error.kind())
}

/// Counts fetches, to prove listings and sizes never download.
struct Counting {
    inner: Directory,
    fetches: Arc<AtomicUsize>,
}

impl Source for Counting {
    fn manifest(&self, tree: TreeId) -> io::Result<Manifest> {
        self.inner.manifest(tree)
    }

    fn fetch(&self, blob: BlobId) -> io::Result<Vec<u8>> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        self.inner.fetch(blob)
    }
}

#[test]
fn pins_the_manifest_and_reads_on_demand() -> io::Result<()> {
    let setup = Setup::new("pins")?;
    let fetches = Arc::new(AtomicUsize::new(0));
    let source = Counting {
        inner: Directory::open(&setup.root.join("origin"))?,
        fetches: Arc::clone(&fetches),
    };
    let workspace = Workspace::create(
        &setup.state(),
        setup.manifest.clone(),
        setup.cache.clone(),
        Some(Box::new(source)),
    )?;
    assert_eq!(workspace.manifest(), &setup.manifest);
    assert_eq!(
        workspace.paths(),
        ["README.md", "src/lib/mod.rs", "src/main.rs"]
    );
    assert_eq!(workspace.size("src/main.rs")?, 13);
    assert_eq!(fetches.load(Ordering::SeqCst), 0, "listing fetched content");
    assert_eq!(workspace.read("README.md")?, b"hello\n");
    assert_eq!(workspace.read("README.md")?, b"hello\n");
    assert_eq!(fetches.load(Ordering::SeqCst), 1, "a cached read fetched");
    assert_eq!(kind(workspace.read("src")), Some(ErrorKind::IsADirectory));
    assert_eq!(
        kind(workspace.size("src/lib")),
        Some(ErrorKind::IsADirectory)
    );
    assert_eq!(kind(workspace.read("missing")), Some(ErrorKind::NotFound));
    Ok(())
}

#[test]
fn writes_deletes_and_renames_privately() -> io::Result<()> {
    let setup = Setup::new("edits")?;
    let mut workspace = setup.create()?;
    workspace.write("notes/todo.txt", b"ship it")?;
    workspace.write("README.md", b"changed\n")?;
    workspace.delete("src/main.rs")?;
    assert_eq!(workspace.read("notes/todo.txt")?, b"ship it");
    assert_eq!(workspace.size("README.md")?, 8);
    assert_eq!(
        kind(workspace.read("src/main.rs")),
        Some(ErrorKind::NotFound)
    );
    assert_eq!(
        kind(workspace.delete("src/main.rs")),
        Some(ErrorKind::NotFound)
    );
    assert_eq!(
        workspace.paths(),
        ["README.md", "notes/todo.txt", "src/lib/mod.rs"]
    );

    // Editor save: write a temporary file, then rename it over the original.
    workspace.write(".README.md.swp", b"saved\n")?;
    workspace.rename(".README.md.swp", "README.md")?;
    assert_eq!(workspace.read("README.md")?, b"saved\n");
    assert_eq!(
        kind(workspace.read(".README.md.swp")),
        Some(ErrorKind::NotFound)
    );
    assert!(!workspace.edits().contains_key(".README.md.swp"));

    // A pinned file moves with its content and leaves a tombstone.
    workspace.rename("src/lib/mod.rs", "src/mod.rs")?;
    assert_eq!(workspace.read("src/mod.rs")?, b"pub mod a;\n");
    assert_eq!(workspace.edits().get("src/lib/mod.rs"), Some(&None));
    assert_eq!(kind(workspace.read("src/lib")), Some(ErrorKind::NotFound));

    // Restoring pinned content drops the edit.
    workspace.write("README.md", b"hello\n")?;
    assert!(!workspace.edits().contains_key("README.md"));
    workspace.rename("src/mod.rs", "src/lib/mod.rs")?;
    assert!(!workspace.edits().contains_key("src/lib/mod.rs"));
    assert!(!workspace.edits().contains_key("src/mod.rs"));
    Ok(())
}

#[test]
fn rejects_collisions_and_invalid_paths() -> io::Result<()> {
    let setup = Setup::new("collisions")?;
    let mut workspace = setup.create()?;
    let before = workspace.edits().clone();
    assert_eq!(
        kind(workspace.write("src", b"x")),
        Some(ErrorKind::IsADirectory)
    );
    assert_eq!(
        kind(workspace.write("README.md/x", b"x")),
        Some(ErrorKind::NotADirectory)
    );
    for error in [
        kind(workspace.size("README.md/x")),
        kind(workspace.read("README.md/x")),
        kind(workspace.delete("README.md/x")),
        kind(workspace.rename("README.md/x", "new")),
    ] {
        assert_eq!(error, Some(ErrorKind::NotADirectory));
    }
    assert_eq!(
        kind(workspace.delete("src/lib")),
        Some(ErrorKind::IsADirectory)
    );
    assert_eq!(
        kind(workspace.rename("README.md", "src")),
        Some(ErrorKind::IsADirectory)
    );
    assert_eq!(
        kind(workspace.rename("README.md", "README.md/inner")),
        Some(ErrorKind::NotADirectory)
    );
    assert_eq!(
        kind(workspace.rename("src", "elsewhere")),
        Some(ErrorKind::IsADirectory)
    );
    assert_eq!(
        kind(workspace.rename("missing", "elsewhere")),
        Some(ErrorKind::NotFound)
    );
    for path in ["", "/abs", "a//b", "a/./b", "../up", "trail/", "nul\0"] {
        assert_eq!(
            kind(workspace.write(path, b"x")),
            Some(ErrorKind::InvalidInput),
            "{path:?}"
        );
        assert_eq!(
            kind(workspace.read(path)),
            Some(ErrorKind::InvalidInput),
            "{path:?}"
        );
    }
    assert_eq!(workspace.edits(), &before);

    // Once a directory empties, a file may take its name.
    workspace.delete("src/lib/mod.rs")?;
    workspace.write("src/lib", b"now a file")?;
    assert_eq!(workspace.read("src/lib")?, b"now a file");
    Ok(())
}

#[test]
fn distinguishes_offline_from_absent() -> io::Result<()> {
    let setup = Setup::new("offline")?;
    drop(setup.create()?);
    let mut workspace = setup.open(false)?;
    assert_eq!(workspace.size("README.md")?, 6);
    assert_eq!(
        kind(workspace.read("README.md")),
        Some(ErrorKind::NotConnected)
    );
    assert_eq!(kind(workspace.read("missing")), Some(ErrorKind::NotFound));
    assert_eq!(
        kind(workspace.rename("README.md", "README.txt")),
        Some(ErrorKind::NotConnected)
    );
    assert!(workspace.edits().is_empty());

    // Private edits and deletes need no network.
    workspace.write("README.md", b"offline edit")?;
    assert_eq!(workspace.read("README.md")?, b"offline edit");
    workspace.delete("src/main.rs")?;
    assert_eq!(
        kind(workspace.read("src/main.rs")),
        Some(ErrorKind::NotFound)
    );
    workspace.rename("README.md", "README.txt")?;
    assert_eq!(workspace.read("README.txt")?, b"offline edit");
    Ok(())
}

#[test]
fn edits_outlive_cache_eviction() -> io::Result<()> {
    let setup = Setup::new("eviction")?;
    let mut workspace = setup.create()?;
    assert_eq!(workspace.read("README.md")?, b"hello\n");
    workspace.write("draft.txt", b"private")?;
    drop(workspace);
    for entry in setup.manifest.files.values() {
        setup.cache.evict(entry.blob)?;
    }
    setup.cache.evict(BlobId::of(b"private"))?;
    let workspace = setup.open(false)?;
    assert_eq!(
        kind(workspace.read("README.md")),
        Some(ErrorKind::NotConnected)
    );
    assert_eq!(workspace.read("draft.txt")?, b"private");
    drop(workspace);
    let workspace = setup.open(true)?;
    assert_eq!(workspace.read("README.md")?, b"hello\n");
    Ok(())
}

#[test]
fn isolates_workspaces_on_one_cache() -> io::Result<()> {
    let setup = Setup::new("isolation")?;
    let other = setup.root.join("other");
    std::fs::create_dir(&other)?;
    let mut first = setup.create()?;
    let mut second = Workspace::create(
        &other,
        setup.manifest.clone(),
        setup.cache.clone(),
        Some(setup.origin()?),
    )?;
    first.write("README.md", b"first\n")?;
    second.delete("README.md")?;
    second.write("only-second", b"2")?;
    assert_eq!(first.read("README.md")?, b"first\n");
    assert_eq!(kind(second.read("README.md")), Some(ErrorKind::NotFound));
    assert_eq!(kind(first.read("only-second")), Some(ErrorKind::NotFound));
    assert_eq!(second.read("src/main.rs")?, b"fn main() {}\n");
    Ok(())
}

#[test]
fn restores_edits_after_restart() -> io::Result<()> {
    let setup = Setup::new("restart")?;
    let mut workspace = setup.create()?;
    workspace.write("README.md", b"persisted\n")?;
    workspace.write("new/file.bin", &[0, 159, 146, 150])?;
    workspace.delete("src/main.rs")?;
    let edits = workspace.edits().clone();
    let paths = workspace.paths();
    drop(workspace);

    let workspace = setup.open(true)?;
    assert_eq!(workspace.manifest(), &setup.manifest);
    assert_eq!(workspace.edits(), &edits);
    assert_eq!(workspace.paths(), paths);
    assert_eq!(workspace.read("new/file.bin")?, [0, 159, 146, 150]);
    assert_eq!(
        kind(workspace.read("src/main.rs")),
        Some(ErrorKind::NotFound)
    );
    Ok(())
}

#[test]
fn locks_state_and_never_overwrites() -> io::Result<()> {
    let setup = Setup::new("locks")?;
    let workspace = setup.create()?;
    assert_eq!(kind(setup.open(true)), Some(ErrorKind::WouldBlock));
    // An existing workspace is reported before its lock is touched.
    assert_eq!(kind(setup.create()), Some(ErrorKind::AlreadyExists));
    drop(workspace);
    assert_eq!(kind(setup.create()), Some(ErrorKind::AlreadyExists));
    let reopened = setup.open(true)?;
    assert_eq!(kind(setup.open(true)), Some(ErrorKind::WouldBlock));
    drop(reopened);
    setup.open(true)?;

    let empty = setup.root.join("empty");
    std::fs::create_dir(&empty)?;
    assert_eq!(
        kind(Workspace::open(&empty, setup.cache.clone(), None)),
        Some(ErrorKind::NotFound)
    );
    assert!(
        std::fs::read_dir(&empty)?.next().is_none(),
        "opening a non-workspace changed it"
    );
    assert_eq!(
        kind(Workspace::create(
            &setup.root.join("absent"),
            setup.manifest.clone(),
            setup.cache.clone(),
            None
        )),
        Some(ErrorKind::NotFound)
    );
    Ok(())
}

#[test]
fn locks_state_across_processes() -> io::Result<()> {
    let setup = Setup::new("process-lock")?;
    let workspace = setup.create()?;
    // `flock -n` takes the same kind of lock from another process.
    let status = std::process::Command::new("flock")
        .arg("-n")
        .arg(setup.state().join("lock"))
        .arg("true")
        .status();
    let Ok(status) = status else {
        return Ok(()); // flock(1) is not installed.
    };
    assert!(!status.success(), "another process took the lock");
    drop(workspace);
    let status = std::process::Command::new("flock")
        .arg("-n")
        .arg(setup.state().join("lock"))
        .arg("true")
        .status()?;
    assert!(status.success());
    Ok(())
}

#[test]
fn rejects_invalid_manifests() -> io::Result<()> {
    let setup = Setup::new("invalid-manifest")?;
    let mut manifest = setup.manifest.clone();
    manifest.tree = TreeId::from_bytes([7; 32]);
    let result = Workspace::create(&setup.state(), manifest, setup.cache.clone(), None);
    assert_eq!(kind(result), Some(ErrorKind::InvalidData));
    assert!(!setup.state().join("manifest.json").exists());
    Ok(())
}

#[test]
fn rejects_corrupt_state_on_reopen() -> io::Result<()> {
    let setup = Setup::new("corrupt")?;
    let mut workspace = setup.create()?;
    workspace.write("draft.txt", b"private")?;
    drop(workspace);
    let blob = setup
        .state()
        .join("blobs")
        .join(BlobId::of(b"private").to_string());
    std::fs::write(&blob, b"tampered")?;
    assert_eq!(kind(setup.open(true)), Some(ErrorKind::InvalidData));
    std::fs::remove_file(&blob)?;
    assert_eq!(kind(setup.open(true)), Some(ErrorKind::InvalidData));
    std::fs::write(setup.state().join("edits.json"), b"{not json")?;
    assert_eq!(kind(setup.open(true)), Some(ErrorKind::InvalidData));
    std::fs::write(
        setup.state().join("edits.json"),
        format!(
            r#"{{"format":1,"tree":"{}","edits":{{"never-pinned":null}}}}"#,
            setup.manifest.tree
        ),
    )?;
    assert_eq!(kind(setup.open(true)), Some(ErrorKind::InvalidData));
    std::fs::write(setup.state().join("manifest.json"), b"[]")?;
    assert_eq!(kind(setup.open(true)), Some(ErrorKind::InvalidData));
    Ok(())
}

#[test]
fn failed_persistence_changes_nothing() -> io::Result<()> {
    let setup = Setup::new("failed-write")?;
    let mut workspace = setup.create()?;
    workspace.write("kept.txt", b"kept")?;
    let edits = workspace.edits().clone();
    // A file in place of the blob directory makes every content write fail.
    let blobs = setup.state().join("blobs");
    std::fs::rename(&blobs, setup.root.join("blobs-aside"))?;
    std::fs::write(&blobs, b"in the way")?;
    assert!(workspace.write("lost.txt", b"lost").is_err());
    // Moving pinned content needs a new private copy, which fails too.
    assert!(workspace.rename("README.md", "moved.txt").is_err());
    assert_eq!(workspace.edits(), &edits);
    assert_eq!(kind(workspace.read("lost.txt")), Some(ErrorKind::NotFound));
    std::fs::remove_file(&blobs)?;
    std::fs::rename(setup.root.join("blobs-aside"), &blobs)?;
    drop(workspace);
    let mut workspace = setup.open(true)?;
    assert_eq!(workspace.edits(), &edits);
    workspace.write("lost.txt", b"found")?;
    assert_eq!(workspace.read("lost.txt")?, b"found");
    Ok(())
}

#[test]
fn checkpoints_into_a_core_change() -> io::Result<()> {
    let setup = Setup::new("checkpoint")?;
    let mut workspace = setup.create()?;
    workspace.write("README.md", b"changed\n")?;
    workspace.delete("src/main.rs")?;
    workspace.rename("src/lib/mod.rs", "src/mod.rs")?;
    workspace.write("added.txt", b"new")?;
    let change = workspace.checkpoint(&setup.base, "mounted")?;
    assert_eq!(change.name(), "mounted");
    assert_eq!(change.base_tree(), setup.base.tree_id());
    let result = litze::compose(&setup.base, &[change])
        .map_err(|error| io::Error::other(error.to_string()))?
        .materialize();
    assert_eq!(result.paths(), workspace.paths());
    for path in workspace.paths() {
        assert_eq!(
            result.read(&path),
            Some(workspace.read(&path)?.as_slice()),
            "{path}"
        );
    }

    let other = Snapshot::new([("README.md", "hello\n")]);
    assert_eq!(
        kind(workspace.checkpoint(&other, "mounted")),
        Some(ErrorKind::InvalidInput)
    );
    Ok(())
}

#[test]
fn restores_uncached_files_offline() -> io::Result<()> {
    let setup = Setup::new("offline-restore")?;
    drop(setup.create()?);
    for entry in setup.manifest.files.values() {
        setup.cache.evict(entry.blob)?;
    }
    let mut workspace = setup.open(false)?;

    // Writing the original content back drops the edit and stays readable.
    workspace.write("README.md", b"edited\n")?;
    workspace.write("README.md", b"hello\n")?;
    assert!(workspace.edits().is_empty());
    assert_eq!(workspace.read("README.md")?, b"hello\n");

    // Editor save of the original content: temporary file, then rename.
    workspace.write("src/main.rs", b"broken")?;
    workspace.write(".main.rs.swp", b"fn main() {}\n")?;
    workspace.rename(".main.rs.swp", "src/main.rs")?;
    assert!(workspace.edits().is_empty());
    assert_eq!(workspace.read("src/main.rs")?, b"fn main() {}\n");

    // The restored content also survives a restart without network.
    drop(workspace);
    let workspace = setup.open(false)?;
    assert_eq!(workspace.read("README.md")?, b"hello\n");
    assert_eq!(workspace.read("src/main.rs")?, b"fn main() {}\n");
    assert_eq!(
        kind(workspace.read("src/lib/mod.rs")),
        Some(ErrorKind::NotConnected)
    );
    Ok(())
}

#[test]
fn failed_cache_seed_keeps_the_edit() -> io::Result<()> {
    let setup = Setup::new("failed-seed")?;
    drop(setup.create()?);
    let mut workspace = setup.open(false)?;
    workspace.write("README.md", b"edited\n")?;
    workspace.write(".swp", b"hello\n")?;
    let edits = workspace.edits().clone();
    let cache = setup.root.join("cache");
    std::fs::rename(&cache, setup.root.join("cache-aside"))?;
    std::fs::write(&cache, b"in the way")?;
    assert!(workspace.write("README.md", b"hello\n").is_err());
    assert!(workspace.rename(".swp", "README.md").is_err());
    assert_eq!(workspace.edits(), &edits);
    assert_eq!(workspace.read("README.md")?, b"edited\n");
    drop(workspace);
    let mut workspace = setup.open(false)?;
    assert_eq!(workspace.edits(), &edits);

    std::fs::remove_file(&cache)?;
    std::fs::rename(setup.root.join("cache-aside"), &cache)?;
    workspace.rename(".swp", "README.md")?;
    assert!(workspace.edits().is_empty());
    assert_eq!(workspace.read("README.md")?, b"hello\n");
    Ok(())
}

#[test]
fn guards_the_state_directory() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let setup = Setup::new("guards")?;
    // Unrelated data: no workspace, no lock, nothing removed.
    let foreign = setup.root.join("foreign");
    std::fs::create_dir(&foreign)?;
    std::fs::write(foreign.join(".tmp-0"), b"mine")?;
    assert_eq!(
        kind(Workspace::create(
            &foreign,
            setup.manifest.clone(),
            setup.cache.clone(),
            None
        )),
        Some(ErrorKind::DirectoryNotEmpty)
    );
    assert_eq!(std::fs::read(foreign.join(".tmp-0"))?, b"mine");
    assert!(!foreign.join("lock").exists());

    let mut workspace = setup.create()?;
    workspace.write("draft.txt", b"private")?;
    let state = setup.state();
    let blob = state.join("blobs").join(BlobId::of(b"private").to_string());
    for path in [
        state.join("lock"),
        state.join("manifest.json"),
        state.join("edits.json"),
        blob,
    ] {
        let mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{}", path.display());
    }
    drop(workspace);

    // Files added later survive reopening.
    std::fs::write(state.join(".tmp-notes"), b"keep")?;
    std::fs::write(state.join("blobs").join("README"), b"keep")?;
    drop(setup.open(true)?);
    assert_eq!(std::fs::read(state.join(".tmp-notes"))?, b"keep");
    assert_eq!(std::fs::read(state.join("blobs").join("README"))?, b"keep");

    // A symbolic link in place of the index is not followed.
    let index = state.join("edits.json");
    std::fs::rename(&index, setup.root.join("edits.json"))?;
    std::os::unix::fs::symlink(setup.root.join("edits.json"), &index)?;
    assert_eq!(kind(setup.open(true)), Some(ErrorKind::InvalidData));

    // A missing index after edits is corrupt state, not an empty overlay.
    std::fs::remove_file(&index)?;
    assert_eq!(kind(setup.open(true)), Some(ErrorKind::InvalidData));

    // A linked state directory resolves to the same workspace.
    std::fs::rename(setup.root.join("edits.json"), &index)?;
    let link = setup.root.join("link");
    std::os::unix::fs::symlink(&state, &link)?;
    let workspace = Workspace::open(&link, setup.cache.clone(), None)?;
    assert_eq!(workspace.read("draft.txt")?, b"private");
    assert_eq!(kind(setup.open(true)), Some(ErrorKind::WouldBlock));
    Ok(())
}
