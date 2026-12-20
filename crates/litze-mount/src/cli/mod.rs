mod remote;

use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    io::{self, Write},
    path::Path,
};

use litze::{RevisionId, Snapshot};
use litze_mount::{Cache, Directory, Manifest, Workspace};
use litze_store::{Collection, Disk, Store};
use serde::Serialize;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const HELP: &str = "litze-mount uses existing, separate directories for the store, origin, private state and shared cache.

  litze-mount import STORE ORIGIN FILE...     Save named relative files as a snapshot
  litze-mount export STORE ORIGIN TREE        Export a saved snapshot for lazy reads
  litze-mount pin STATE CACHE ORIGIN TREE     Start a private workspace
  litze-mount mount STATE CACHE ORIGIN DIR    Mount on an empty directory (Linux only)
  litze-mount status STATE CACHE              List private, cached and missing files
  litze-mount cat STATE CACHE ORIGIN FILE     Read one file
  litze-mount prefetch STATE CACHE ORIGIN [FILE]
  litze-mount evict CACHE BLOB                Discard one shared clean blob
  litze-mount checkpoint STATE CACHE STORE NAME  Save and hold a revision
  litze-mount hold STATE CACHE STORE REVISION   Keep a revision of the pinned tree
  litze-mount unhold STATE CACHE STORE REVISION Release this workspace's hold
  litze-mount held STATE CACHE STORE            List held revisions
  litze-mount gc STORE [--apply] REVISION...    Preview or delete unheld drafts
  litze-mount version                         Show the version

For reads, ORIGIN is a directory, ssh://host/absolute/path or - for offline.
On Linux, unmount with fusermount3 -u DIR before reopening the same state.
Only use trusted origins. The origin exposes every file you export.
Checkpoints stay held until unhold. gc only previews unless --apply.";

/// The JSON report of `gc`.
#[derive(Serialize)]
struct Report<'a> {
    applied: bool,
    #[serde(flatten)]
    collection: &'a Collection,
}

fn gc(store: &str, apply: bool, revisions: &[String]) -> Result<()> {
    if revisions.is_empty() {
        return Err("gc needs at least one revision".into());
    }
    separate(&[store])?;
    let candidates = revisions
        .iter()
        .map(|id| id.parse())
        .collect::<std::result::Result<Vec<RevisionId>, _>>()?;
    let collection = litze_store::collect(Path::new(store), &candidates, apply)?;
    println!(
        "{}",
        serde_json::to_string(&Report {
            applied: apply,
            collection: &collection,
        })?
    );
    Ok(())
}

fn separate(paths: &[&str]) -> Result<()> {
    let mut roots = Vec::new();
    for path in paths {
        let root = fs::canonicalize(path)?;
        if !root.is_dir() {
            return Err(format!("{path} must be a directory").into());
        }
        for other in &roots {
            if root.starts_with(other) || Path::new(other).starts_with(&root) {
                return Err("use separate, non-nested directories".into());
            }
        }
        roots.push(root);
    }
    Ok(())
}

fn open(state: &str, cache: &str, origin: &str, extra: Option<&str>) -> Result<Workspace> {
    let mut paths = vec![state, cache];
    if origin != "-" && !origin.starts_with("ssh://") {
        paths.push(origin);
    }
    paths.extend(extra);
    separate(&paths)?;
    Ok(Workspace::open(
        Path::new(state),
        Cache::open(Path::new(cache))?,
        remote::source(origin)?,
    )?)
}

fn import(files: &[String]) -> Result<Snapshot> {
    let mut contents = BTreeMap::new();
    for path in files {
        if path.split('/').any(|p| matches!(p, "" | "." | ".."))
            || Path::new(path)
                .ancestors()
                .filter(|p| !p.as_os_str().is_empty())
                .any(Path::is_symlink)
            || !fs::metadata(path)?.is_file()
        {
            return Err(
                format!("expected a relative regular file without symlinks: {path}").into(),
            );
        }
        contents.insert(path.as_str(), fs::read(path)?);
    }
    let snapshot = Snapshot::new(contents);
    Manifest::from_snapshot(&snapshot)?;
    Ok(snapshot)
}

fn status(state: &str, cache: &str) -> Result<()> {
    let view = open(state, cache, "-", None)?;
    let shared = Cache::open(Path::new(cache))?;
    println!("Tree {}", view.manifest().tree);
    for (path, edit) in view.edits() {
        let label = if edit.is_some() { "private" } else { "deleted" };
        println!("{label} {path}");
    }
    for (path, entry) in &view.manifest().files {
        if !view.edits().contains_key(path) {
            let label = match shared.read(entry, None) {
                Ok(_) => "cached",
                Err(e) if e.kind() == io::ErrorKind::NotConnected => "missing",
                Err(e) if e.kind() == io::ErrorKind::InvalidData => "corrupt",
                Err(e) => return Err(e.into()),
            };
            println!("{label} {path} {}", entry.blob);
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn mount(state: &str, cache: &str, origin: &str, dir: &str) -> Result<()> {
    if fs::read_dir(dir)?.next().transpose()?.is_some() {
        return Err("mount directory must be empty".into());
    }
    let view = open(state, cache, origin, Some(dir))?;
    litze_mount::mount(view, Path::new(dir))?;
    Ok(())
}

pub(super) fn run(args: &[String]) -> Result<()> {
    match args {
        [cmd] if cmd == "--help" || cmd == "-h" => println!("{HELP}"),
        [cmd] if matches!(cmd.as_str(), "version" | "-V" | "--version") => {
            println!("litze-mount {}", env!("CARGO_PKG_VERSION"));
        }
        [cmd, store, origin, files @ ..] if cmd == "import" && !files.is_empty() => {
            separate(&[store, origin])?;
            let base = import(files)?;
            let id = Store::new(Disk::open(store)?).put_snapshot(&base)?;
            Directory::open(Path::new(origin))?.publish(&base)?;
            println!("{id}");
        }
        [cmd, store, origin, tree] if cmd == "export" => {
            separate(&[store, origin])?;
            let base = Store::new(Disk::open(store)?).snapshot(tree.parse()?)?;
            println!(
                "{}",
                Directory::open(Path::new(origin))?.publish(&base)?.tree
            );
        }
        [cmd, origin, kind, id] if cmd == "serve" => return remote::serve(origin, kind, id),
        [cmd, state, cache, origin, tree] if cmd == "pin" => {
            if origin == "-" {
                return Err("pinning requires an origin".into());
            }
            if origin.starts_with("ssh://") {
                separate(&[state, cache])?;
            } else {
                separate(&[state, cache, origin])?;
            }
            let source = remote::source(origin)?.ok_or("pinning requires an origin")?;
            let manifest = source.manifest(tree.parse()?)?;
            Workspace::create(
                Path::new(state),
                manifest,
                Cache::open(Path::new(cache))?,
                Some(source),
            )?;
            println!("Pinned {tree}");
        }
        #[cfg(target_os = "linux")]
        [cmd, state, cache, origin, dir] if cmd == "mount" => {
            return mount(state, cache, origin, dir);
        }
        #[cfg(not(target_os = "linux"))]
        [cmd, ..] if cmd == "mount" => return Err("mount is only available on Linux".into()),
        [cmd, state, cache] if cmd == "status" => return status(state, cache),
        [cmd, state, cache, origin, path] if cmd == "cat" => {
            io::stdout()
                .lock()
                .write_all(&open(state, cache, origin, None)?.read(path)?)?;
        }
        [cmd, state, cache, origin, paths @ ..] if cmd == "prefetch" && paths.len() <= 1 => {
            let view = open(state, cache, origin, None)?;
            let files = if paths.is_empty() {
                view.paths()
            } else {
                paths.to_vec()
            };
            for path in &files {
                view.read(path)?;
            }
            println!("Available offline now: {} files", files.len());
        }
        [cmd, cache, id] if cmd == "evict" => {
            Cache::open(Path::new(cache))?.evict(id.parse()?)?;
        }
        [cmd, state, cache, store, name] if cmd == "checkpoint" => {
            let mut view = open(state, cache, "-", Some(store))?;
            let mut store = Store::new(Disk::open(store)?);
            println!("{}", view.save_checkpoint(&mut store, name)?);
        }
        [cmd, state, cache, store, revision] if cmd == "hold" || cmd == "unhold" => {
            let revision = revision.parse()?;
            let mut view = open(state, cache, "-", Some(store))?;
            let mut store = Store::new(Disk::open(store)?);
            if cmd == "hold" {
                view.hold(&mut store, revision)?;
            } else {
                view.unhold(&mut store, revision)?;
            }
        }
        [cmd, state, cache, store] if cmd == "held" => {
            let view = open(state, cache, "-", Some(store))?;
            let store = Store::new(Disk::open(store)?);
            let mut out = io::stdout().lock();
            for revision in view.held(&store)? {
                writeln!(out, "{revision}")?;
            }
        }
        [cmd, store, flag, revisions @ ..] if cmd == "gc" && flag == "--apply" => {
            return gc(store, true, revisions);
        }
        [cmd, store, revisions @ ..] if cmd == "gc" => return gc(store, false, revisions),
        _ => return Err(HELP.into()),
    }
    Ok(())
}
