//! Origins, manifests and the verified blob cache.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    missing_docs
)]

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use litze::{BlobId, Snapshot, TreeId};
use litze_mount::{Cache, Directory, Entry, Manifest, Source};

/// A fresh, empty directory under Cargo's per-test scratch space.
fn fresh(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("litze-mount-source")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn sample() -> Snapshot {
    Snapshot::new([
        ("README.md", b"hello\n".as_slice()),
        ("src/lib.rs", b"pub fn f() {}\n".as_slice()),
        ("src/deep/mod.rs", b"".as_slice()),
    ])
}

fn kind<T: std::fmt::Debug>(result: io::Result<T>) -> ErrorKind {
    result.unwrap_err().kind()
}

/// Counts fetches and can serve wrong bytes.
struct Counting {
    inner: Directory,
    fetches: AtomicUsize,
    lie: bool,
}

impl Counting {
    fn new(inner: Directory) -> Self {
        Self {
            inner,
            fetches: AtomicUsize::new(0),
            lie: false,
        }
    }

    fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }
}

impl Source for Counting {
    fn manifest(&self, tree: TreeId) -> io::Result<Manifest> {
        self.inner.manifest(tree)
    }

    fn fetch(&self, blob: BlobId) -> io::Result<Vec<u8>> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        if self.lie {
            Ok(b"wrong bytes".to_vec())
        } else {
            self.inner.fetch(blob)
        }
    }
}

/// Fails every fetch with `NotFound`, like a source that lost a blob.
struct Lost;

impl Source for Lost {
    fn manifest(&self, _: TreeId) -> io::Result<Manifest> {
        Err(ErrorKind::NotFound.into())
    }

    fn fetch(&self, _: BlobId) -> io::Result<Vec<u8>> {
        Err(ErrorKind::NotFound.into())
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn entry(manifest: &Manifest, path: &str) -> Entry {
    manifest.files[path].clone()
}

#[test]
fn manifest_describes_snapshot_without_content() {
    let snapshot = sample();
    let manifest = Manifest::from_snapshot(&snapshot).unwrap();
    assert_eq!(manifest.tree, snapshot.tree_id());
    let paths: Vec<&str> = manifest.files.keys().map(String::as_str).collect();
    assert_eq!(paths, ["README.md", "src/deep/mod.rs", "src/lib.rs"]);
    let readme = entry(&manifest, "README.md");
    assert_eq!(readme.size, 6);
    assert_eq!(readme.blob, BlobId::of(b"hello\n"));
    assert_eq!(Some(readme.file), snapshot.file_id("README.md"));
    manifest.validate().unwrap();

    let json = serde_json::to_string(&manifest).unwrap();
    let back: Manifest = serde_json::from_str(&json).unwrap();
    assert_eq!(back, manifest);
}

#[test]
fn empty_snapshot_has_valid_manifest() {
    let snapshot = Snapshot::new(Vec::<(&str, &[u8])>::new());
    let manifest = Manifest::from_snapshot(&snapshot).unwrap();
    assert!(manifest.files.is_empty());
    manifest.validate().unwrap();
}

#[test]
fn unsafe_snapshot_paths_are_invalid_input() {
    let long = "x".repeat(256);
    for path in [
        "", "/abs", "a/", "a//b", "./a", "a/../b", "..", "a\0b", &long,
    ] {
        let snapshot = Snapshot::new([(path, b"x".as_slice())]);
        assert_eq!(
            kind(Manifest::from_snapshot(&snapshot)),
            ErrorKind::InvalidInput,
            "{path:?}"
        );
    }
}

#[test]
fn file_below_file_is_rejected() {
    let snapshot = Snapshot::new([("a", b"1".as_slice()), ("a/b", b"2".as_slice())]);
    assert_eq!(
        kind(Manifest::from_snapshot(&snapshot)),
        ErrorKind::InvalidData
    );
    // A shared prefix that is not an ancestor is fine.
    let snapshot = Snapshot::new([("a", b"1".as_slice()), ("ab/c", b"2".as_slice())]);
    Manifest::from_snapshot(&snapshot).unwrap();
}

#[test]
fn tampered_manifests_fail_validation() {
    let manifest = Manifest::from_snapshot(&sample()).unwrap();

    let mut renamed = manifest.clone();
    let moved = renamed.files.remove("README.md").unwrap();
    renamed.files.insert("README.txt".into(), moved);
    assert_eq!(kind(renamed.validate()), ErrorKind::InvalidData);

    let mut reblobbed = manifest.clone();
    reblobbed.files.get_mut("README.md").unwrap().blob = BlobId::of(b"other");
    assert_eq!(kind(reblobbed.validate()), ErrorKind::InvalidData);

    let mut duplicate = manifest.clone();
    let copy = entry(&manifest, "README.md");
    duplicate.files.insert("COPY.md".into(), copy);
    assert_eq!(kind(duplicate.validate()), ErrorKind::InvalidData);

    let mut unsafe_path = manifest.clone();
    let copy = entry(&manifest, "README.md");
    unsafe_path.files.remove("README.md");
    unsafe_path.files.insert("../README.md".into(), copy);
    assert_eq!(kind(unsafe_path.validate()), ErrorKind::InvalidData);

    let mut retargeted = manifest;
    retargeted.tree = sample_other().tree_id();
    assert_eq!(kind(retargeted.validate()), ErrorKind::InvalidData);
}

fn sample_other() -> Snapshot {
    Snapshot::new([("other", b"o".as_slice())])
}

#[test]
fn open_requires_existing_directory() {
    let dir = fresh("open");
    let missing = dir.join("missing");
    assert_eq!(kind(Directory::open(&missing)), ErrorKind::NotFound);
    assert_eq!(kind(Cache::open(&missing)), ErrorKind::NotFound);
    let file = dir.join("file");
    fs::write(&file, b"x").unwrap();
    assert_eq!(kind(Directory::open(&file)), ErrorKind::NotADirectory);
    assert_eq!(kind(Cache::open(&file)), ErrorKind::NotADirectory);
}

#[test]
fn publish_serves_verified_manifest_and_blobs() {
    let root = fresh("publish");
    let origin = Directory::open(&root).unwrap();
    let snapshot = sample();
    let manifest = origin.publish(&snapshot).unwrap();
    assert_eq!(manifest, Manifest::from_snapshot(&snapshot).unwrap());
    assert_eq!(origin.manifest(snapshot.tree_id()).unwrap(), manifest);
    assert_eq!(
        origin.fetch(BlobId::of(b"pub fn f() {}\n")).unwrap(),
        b"pub fn f() {}\n"
    );
    assert_eq!(origin.fetch(BlobId::of(b"")).unwrap(), b"");

    let before = names(&root);
    assert_eq!(before.len(), 4, "three blobs and one manifest: {before:?}");
    assert!(before.iter().all(|name| !name.starts_with(".litze-tmp-")));
    assert_eq!(origin.publish(&snapshot).unwrap(), manifest);
    assert_eq!(names(&root), before);

    // A second tree shares the first tree's blobs.
    let next = Snapshot::new([("README.md", b"hello\n".as_slice())]);
    origin.publish(&next).unwrap();
    assert_eq!(names(&root).len(), 5);
}

#[test]
fn unavailable_origin_content_is_not_connected() {
    let root = fresh("unavailable");
    let origin = Directory::open(&root).unwrap();
    let snapshot = sample();
    origin.publish(&snapshot).unwrap();
    assert_eq!(
        kind(origin.manifest(sample_other().tree_id())),
        ErrorKind::NotConnected
    );
    assert_eq!(
        kind(origin.fetch(BlobId::of(b"never stored"))),
        ErrorKind::NotConnected
    );
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        kind(origin.manifest(snapshot.tree_id())),
        ErrorKind::NotConnected
    );
    assert_eq!(
        kind(origin.fetch(BlobId::of(b"hello\n"))),
        ErrorKind::NotConnected
    );
}

#[test]
fn corrupt_origin_content_is_invalid_data() {
    let root = fresh("corrupt-origin");
    let origin = Directory::open(&root).unwrap();
    let snapshot = sample();
    let manifest = origin.publish(&snapshot).unwrap();
    let blob = BlobId::of(b"hello\n");
    let blob_path = root.join(format!("blob-{blob}"));
    let tree_path = root.join(format!("tree-{}.json", manifest.tree));
    assert!(blob_path.is_file() && tree_path.is_file());

    fs::write(&blob_path, b"jello\n").unwrap();
    assert_eq!(kind(origin.fetch(blob)), ErrorKind::InvalidData);
    // Republishing repairs a corrupt blob.
    origin.publish(&snapshot).unwrap();
    assert_eq!(origin.fetch(blob).unwrap(), b"hello\n");

    fs::write(&tree_path, b"{ not json").unwrap();
    assert_eq!(kind(origin.manifest(manifest.tree)), ErrorKind::InvalidData);

    let mut forged = manifest.clone();
    forged.files.get_mut("README.md").unwrap().size = 7;
    fs::write(&tree_path, serde_json::to_vec(&forged).unwrap()).unwrap();
    // Size is not part of the tree identity, but the manifest is still
    // checked against the stored blobs when the cache reads them.
    let read = origin.manifest(manifest.tree).unwrap();
    let cache_dir = fresh("corrupt-origin-cache");
    let cache = Cache::open(&cache_dir).unwrap();
    assert_eq!(
        kind(cache.read(&entry(&read, "README.md"), Some(&origin))),
        ErrorKind::InvalidData
    );

    let mut swapped = manifest.clone();
    swapped.files.get_mut("README.md").unwrap().blob = BlobId::of(b"x");
    fs::write(&tree_path, serde_json::to_vec(&swapped).unwrap()).unwrap();
    assert_eq!(kind(origin.manifest(manifest.tree)), ErrorKind::InvalidData);

    // A valid manifest stored under another tree's name is rejected.
    let other = Manifest::from_snapshot(&sample_other()).unwrap();
    fs::write(&tree_path, serde_json::to_vec(&other).unwrap()).unwrap();
    assert_eq!(kind(origin.manifest(manifest.tree)), ErrorKind::InvalidData);
}

#[test]
fn cache_fetches_only_on_miss_and_serves_offline() {
    let origin_dir = fresh("cache-origin");
    let cache_dir = fresh("cache");
    let origin = Directory::open(&origin_dir).unwrap();
    let manifest = origin.publish(&sample()).unwrap();
    let source = Counting::new(origin);
    let cache = Cache::open(&cache_dir).unwrap();
    let readme = entry(&manifest, "README.md");

    assert_eq!(kind(cache.read(&readme, None)), ErrorKind::NotConnected);
    assert_eq!(cache.read(&readme, Some(&source)).unwrap(), b"hello\n");
    assert_eq!(source.fetches(), 1);
    assert_eq!(cache.read(&readme, Some(&source)).unwrap(), b"hello\n");
    assert_eq!(cache.read(&readme, None).unwrap(), b"hello\n");
    assert_eq!(source.fetches(), 1);

    let empty = entry(&manifest, "src/deep/mod.rs");
    assert_eq!(cache.read(&empty, Some(&source)).unwrap(), b"");
    assert_eq!(cache.read(&empty, None).unwrap(), b"");
    assert_eq!(source.fetches(), 2);
    assert!(
        names(&cache_dir)
            .iter()
            .all(|name| name.starts_with("cached-"))
    );
}

#[test]
fn cache_rejects_wrong_source_bytes() {
    let origin_dir = fresh("liar-origin");
    let cache_dir = fresh("liar-cache");
    let origin = Directory::open(&origin_dir).unwrap();
    let manifest = origin.publish(&sample()).unwrap();
    let mut source = Counting::new(origin);
    source.lie = true;
    let cache = Cache::open(&cache_dir).unwrap();
    let readme = entry(&manifest, "README.md");
    assert_eq!(
        kind(cache.read(&readme, Some(&source))),
        ErrorKind::InvalidData
    );
    assert_eq!(names(&cache_dir), Vec::<String>::new());

    // Right identity, wrong declared size.
    source.lie = false;
    let mut sized = readme;
    sized.size += 1;
    assert_eq!(
        kind(cache.read(&sized, Some(&source))),
        ErrorKind::InvalidData
    );
    assert_eq!(names(&cache_dir), Vec::<String>::new());
}

#[test]
fn source_missing_blob_is_not_connected() {
    let cache = Cache::open(&fresh("lost-cache")).unwrap();
    let manifest = Manifest::from_snapshot(&sample()).unwrap();
    assert_eq!(
        kind(cache.read(&entry(&manifest, "README.md"), Some(&Lost))),
        ErrorKind::NotConnected
    );
}

#[test]
fn corrupt_cache_copy_is_replaced_or_reported() {
    let origin_dir = fresh("heal-origin");
    let cache_dir = fresh("heal-cache");
    let origin = Directory::open(&origin_dir).unwrap();
    let manifest = origin.publish(&sample()).unwrap();
    let source = Counting::new(origin);
    let cache = Cache::open(&cache_dir).unwrap();
    let readme = entry(&manifest, "README.md");
    let cached = cache_dir.join(format!("cached-{}", readme.blob));

    cache.read(&readme, Some(&source)).unwrap();
    fs::write(&cached, b"jello\n").unwrap();
    assert_eq!(cache.read(&readme, Some(&source)).unwrap(), b"hello\n");
    assert_eq!(source.fetches(), 2);
    assert_eq!(fs::read(&cached).unwrap(), b"hello\n");

    fs::write(&cached, b"truncated").unwrap();
    assert_eq!(kind(cache.read(&readme, None)), ErrorKind::InvalidData);
    assert_eq!(fs::read(&cached).unwrap(), b"truncated");
    cache.evict(readme.blob).unwrap();
    assert_eq!(kind(cache.read(&readme, None)), ErrorKind::NotConnected);
}

#[test]
fn evict_is_idempotent_and_targeted() {
    let origin_dir = fresh("evict-origin");
    let cache_dir = fresh("evict-cache");
    let origin = Directory::open(&origin_dir).unwrap();
    let manifest = origin.publish(&sample()).unwrap();
    let cache = Cache::open(&cache_dir).unwrap();
    fs::write(cache_dir.join("unrelated"), b"keep").unwrap();
    let readme = entry(&manifest, "README.md");
    let lib = entry(&manifest, "src/lib.rs");
    cache.read(&readme, Some(&origin)).unwrap();
    cache.read(&lib, Some(&origin)).unwrap();

    cache.evict(readme.blob).unwrap();
    cache.evict(readme.blob).unwrap();
    cache.evict(BlobId::of(b"never cached")).unwrap();
    assert_eq!(kind(cache.read(&readme, None)), ErrorKind::NotConnected);
    assert_eq!(cache.read(&lib, None).unwrap(), b"pub fn f() {}\n");
    assert_eq!(fs::read(cache_dir.join("unrelated")).unwrap(), b"keep");
}

#[test]
fn concurrent_installs_share_one_verified_copy() {
    let origin_dir = fresh("race-origin");
    let cache_dir = fresh("race-cache");
    let origin = Directory::open(&origin_dir).unwrap();
    let content = vec![7_u8; 1 << 20];
    let snapshot = Snapshot::new([("big", content.as_slice())]);
    let manifest = origin.publish(&snapshot).unwrap();
    let big = entry(&manifest, "big");
    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));
    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let barrier = Arc::clone(&barrier);
            let origin = origin.clone();
            let cache = Cache::open(&cache_dir).unwrap();
            let big = big.clone();
            std::thread::spawn(move || {
                barrier.wait();
                cache.read(&big, Some(&origin))
            })
        })
        .collect();
    for handle in handles {
        assert_eq!(handle.join().unwrap().unwrap(), content);
    }
    assert_eq!(names(&cache_dir), [format!("cached-{}", big.blob)]);
    let cache = Cache::open(&cache_dir).unwrap();
    assert_eq!(cache.read(&big, None).unwrap(), content);
}

#[test]
fn source_is_object_safe_and_send() {
    fn assert_send<T: Send>(_: &T) {}
    let origin = Directory::open(&fresh("object")).unwrap();
    let boxed: Box<dyn Source> = Box::new(origin);
    assert_send(&boxed);
    assert_eq!(kind(boxed.fetch(BlobId::of(b"x"))), ErrorKind::NotConnected);
}

#[test]
fn eviction_and_bad_lengths_cannot_remove_original_bytes() {
    let dir = fresh("namespace");
    let origin = Directory::open(&dir).unwrap();
    let cache = Cache::open(&dir).unwrap();
    let manifest = origin.publish(&sample()).unwrap();
    let file = entry(&manifest, "README.md");
    cache.evict(file.blob).unwrap();
    assert_eq!(cache.read(&file, Some(&origin)).unwrap(), b"hello\n");
    let mut invalid = file.clone();
    invalid.size = 0;
    assert_eq!(kind(cache.read(&invalid, None)), ErrorKind::InvalidData);
    assert_eq!(cache.read(&file, None).unwrap(), b"hello\n");
}
