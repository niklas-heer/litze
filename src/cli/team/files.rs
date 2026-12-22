//! Read trees from Git and from agent workspaces, and write trees to disk.
//!
//! Edits cover plain regular files. Symlinks tracked at the base are carried
//! unchanged (see `links`). Other symlinks, submodules, special files and
//! paths with `.git` components are refused rather than skipped. Git runs
//! without inherited `GIT_*` variables, without filters and without any
//! command-line interpolation of file contents.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use super::links::{self, Links};
use super::{File, Tree};

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn context(error: &io::Error, what: &str) -> io::Error {
    io::Error::new(error.kind(), format!("{what}: {error}"))
}

/// A `git` command in `dir` that ignores the caller's `GIT_*` environment, so
/// variables such as `GIT_DIR` or `GIT_INDEX_FILE` cannot redirect it.
fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(&key);
        }
    }
    command
        .current_dir(dir)
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(Stdio::null());
    command
}

fn run_git(dir: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    let output = git(dir)
        .args(args)
        .output()
        .map_err(|error| context(&error, "cannot run git"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!(
            "git {} failed in {}: {}",
            args.join(" "),
            dir.display(),
            stderr.trim()
        )));
    }
    Ok(output.stdout)
}

fn check_object_id(id: &str) -> io::Result<()> {
    let hex = id
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if hex && (id.len() == 40 || id.len() == 64) {
        Ok(())
    } else {
        Err(invalid(format!("{id:?} is not a full Git object ID")))
    }
}

/// Checks that `repo` is the root of a Git working tree and returns the full
/// commit ID of its `HEAD`.
pub(super) fn head(repo: &Path) -> io::Result<String> {
    let top = run_git(repo, &["rev-parse", "--show-toplevel"])?;
    let top = String::from_utf8(top).map_err(|_| invalid("the Git root path is not UTF-8"))?;
    let top = PathBuf::from(top.strip_suffix('\n').unwrap_or(&top));
    let here =
        fs::canonicalize(repo).map_err(|error| context(&error, &repo.display().to_string()))?;
    if fs::canonicalize(&top)? != here {
        return Err(invalid(format!(
            "{} is not the root of its Git repository; run the command from {}",
            repo.display(),
            top.display()
        )));
    }
    let commit = run_git(repo, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .map_err(|_| invalid(format!("{} has no commit at HEAD yet", repo.display())))?;
    let commit = String::from_utf8(commit).map_err(|_| invalid("HEAD is not UTF-8"))?;
    let commit = commit.trim().to_owned();
    check_object_id(&commit)?;
    Ok(commit)
}

/// One record of `git ls-tree -z`.
struct Entry {
    mode: String,
    kind: String,
    object: String,
    path: String,
}

impl Entry {
    /// Whether the entry is executable, or an error for anything that is not a
    /// plain regular file.
    fn executable(&self) -> io::Result<bool> {
        match (self.kind.as_str(), self.mode.as_str()) {
            ("blob", "100644") => Ok(false),
            ("blob", "100755") => Ok(true),
            ("blob", "120000") => Err(invalid(format!(
                "{} is a symlink; name the file it points to instead",
                self.path
            ))),
            ("commit", _) => Err(invalid(format!(
                "{} is a submodule; submodules are not supported",
                self.path
            ))),
            ("tree", _) => Err(invalid(format!("{} is a directory, not a file", self.path))),
            (kind, mode) => Err(invalid(format!(
                "{} has unsupported Git type {kind} and mode {mode}",
                self.path
            ))),
        }
    }
}

fn parse_ls_tree(listing: &[u8]) -> io::Result<Vec<Entry>> {
    listing
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .map(parse_entry)
        .collect()
}

fn parse_entry(record: &[u8]) -> io::Result<Entry> {
    let record = std::str::from_utf8(record).map_err(|_| {
        invalid(format!(
            "Git path {:?} is not UTF-8",
            String::from_utf8_lossy(record)
        ))
    })?;
    let malformed = || invalid(format!("unexpected git ls-tree output {record:?}"));
    let (meta, path) = record.split_once('\t').ok_or_else(malformed)?;
    let mut fields = meta.split(' ');
    let (Some(mode), Some(kind), Some(object), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(malformed());
    };
    check_object_id(object)?;
    Ok(Entry {
        mode: mode.to_owned(),
        kind: kind.to_owned(),
        object: object.to_owned(),
        path: path.to_owned(),
    })
}

/// Reads blobs with one `git cat-file --batch` process, in the given order.
fn read_blobs(repo: &Path, objects: &[&str]) -> io::Result<Vec<Vec<u8>>> {
    if objects.is_empty() {
        return Ok(Vec::new());
    }
    let mut child = git(repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| context(&error, "cannot run git cat-file"))?;
    let mut request = Vec::new();
    for object in objects {
        request.extend_from_slice(object.as_bytes());
        request.push(b'\n');
    }
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("git cat-file has no input"))?;
    // Write from a thread so a full output pipe cannot block the request.
    let writer = std::thread::spawn(move || stdin.write_all(&request));
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("git cat-file has no output"))?;
    let mut reader = BufReader::new(stdout);
    let read: io::Result<Vec<Vec<u8>>> = objects
        .iter()
        .map(|object| read_blob(&mut reader, object))
        .collect();
    if read.is_err() {
        child.kill().ok();
    }
    drop(reader);
    let written = writer
        .join()
        .map_err(|_| io::Error::other("git cat-file input thread failed"))?;
    let mut stderr = Vec::new();
    if let Some(mut pipe) = child.stderr.take() {
        pipe.read_to_end(&mut stderr).ok();
    }
    let status = child.wait()?;
    let blobs = read?;
    written.map_err(|error| context(&error, "cannot write to git cat-file"))?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "git cat-file failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&stderr).trim()
        )));
    }
    Ok(blobs)
}

fn read_blob(reader: &mut impl BufRead, object: &str) -> io::Result<Vec<u8>> {
    let mut header = Vec::new();
    reader.read_until(b'\n', &mut header)?;
    let header = String::from_utf8_lossy(&header);
    let line = header.strip_suffix('\n').unwrap_or(&header);
    let mut fields = line.split(' ');
    let (Some(id), Some("blob"), Some(size), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(invalid(format!(
            "Git object {object} is not a readable blob: {line:?}"
        )));
    };
    if id != object {
        return Err(invalid(format!("git cat-file returned {id} for {object}")));
    }
    let size: usize = size
        .parse()
        .map_err(|_| invalid(format!("bad size {size:?} for Git object {object}")))?;
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes)?;
    let mut end = [0];
    reader.read_exact(&mut end)?;
    if end != *b"\n" {
        return Err(invalid(format!(
            "malformed git cat-file output for {object}"
        )));
    }
    Ok(bytes)
}

/// Reads every file of `commit` in `repo`: raw blob bytes and executable
/// bits. Returns its symlinks separately, checked to stay inside the project.
pub(super) fn snapshot(repo: &Path, commit: &str) -> io::Result<(Tree, Links)> {
    check_object_id(commit)?;
    let listing = run_git(repo, &["ls-tree", "-r", "-z", "--full-tree", commit])?;
    let (linked, entries): (Vec<Entry>, Vec<Entry>) = parse_ls_tree(&listing)?
        .into_iter()
        .partition(|entry| entry.kind == "blob" && entry.mode == "120000");
    let mut modes = Vec::with_capacity(entries.len());
    for entry in &entries {
        validate(&entry.path)?;
        modes.push(entry.executable()?);
    }
    let objects: Vec<&str> = entries
        .iter()
        .chain(&linked)
        .map(|entry| entry.object.as_str())
        .collect();
    let mut blobs = read_blobs(repo, &objects)?.into_iter();
    let tree = entries
        .into_iter()
        .zip(modes)
        .zip(blobs.by_ref())
        .map(|((entry, executable), bytes)| (entry.path, File { bytes, executable }))
        .collect();
    let mut links = Links::new();
    for (entry, target) in linked.into_iter().zip(blobs) {
        let target = String::from_utf8(target)
            .map_err(|_| invalid(format!("{} is a symlink to a non-UTF-8 path", entry.path)))?;
        links.insert(entry.path, target);
    }
    links::check(&links)?;
    Ok((tree, links))
}

/// Reads one file from `HEAD` of `repo` and returns the commit ID with it.
pub(super) fn borrow(repo: &Path, source: &str) -> io::Result<(String, File)> {
    validate(source)?;
    let commit = head(repo)?;
    let listing = run_git(
        repo,
        &["ls-tree", "-z", "--full-tree", &commit, "--", source],
    )?;
    let entry = parse_ls_tree(&listing)?
        .into_iter()
        .find(|entry| entry.path == source)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} has no file {source} at HEAD {commit}", repo.display()),
            )
        })?;
    let executable = entry.executable()?;
    let bytes = read_blobs(repo, &[entry.object.as_str()])?
        .pop()
        .ok_or_else(|| io::Error::other("git cat-file returned nothing"))?;
    Ok((commit, File { bytes, executable }))
}

/// Accepts a safe relative file path: UTF-8, `/`-separated, no empty, `.`,
/// `..` or `.git` components (in any case), no backslashes or control
/// characters.
pub(super) fn validate(path: &str) -> io::Result<()> {
    let reason = if path.is_empty() {
        Some("it is empty")
    } else if path.chars().any(|c| c.is_control() || c == '\\') {
        Some("it contains a control character or backslash")
    } else {
        path.split('/').find_map(|component| {
            if component.is_empty() {
                Some("it must be relative, without empty components")
            } else if component == "." || component == ".." {
                Some("it contains . or ..")
            } else if component.eq_ignore_ascii_case(".git") {
                Some("it contains a .git component")
            } else {
                None
            }
        })
    };
    match reason {
        Some(reason) => Err(invalid(format!("unsafe path {path:?}: {reason}"))),
        None => Ok(()),
    }
}

/// Writes `tree` and then `links` into the new directory `root`, which must
/// not exist yet.
pub(super) fn materialize(root: &Path, tree: &Tree, links: &Links) -> io::Result<()> {
    fs::create_dir(root)
        .map_err(|error| context(&error, &format!("cannot create {}", root.display())))?;
    // Only undo a directory creation that succeeded in this call.
    let result = populate(root, tree).and_then(|()| links::create(root, links));
    if result.is_err() {
        fs::remove_dir_all(root).ok();
    }
    result
}

fn populate(root: &Path, tree: &Tree) -> io::Result<()> {
    for (path, file) in tree {
        validate(path)?;
        let target = root.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                context(&error, &format!("cannot create the directory for {path}"))
            })?;
        }
        write_new(&target, file)
            .map_err(|error| context(&error, &format!("cannot write {}", target.display())))?;
    }
    Ok(())
}

fn write_new(target: &Path, file: &File) -> io::Result<()> {
    let mut handle = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    handle.write_all(&file.bytes)?;
    drop(handle);
    set_executable(target, file.executable)
}

#[cfg(unix)]
fn set_executable(target: &Path, executable: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if executable { 0o755 } else { 0o644 };
    fs::set_permissions(target, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_executable(_target: &Path, _executable: bool) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn is_executable(metadata: &fs::Metadata, _fallback: bool) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &fs::Metadata, fallback: bool) -> bool {
    fallback
}

/// Converts a path below `root` to a `/`-separated relative string.
fn relative(root: &Path, path: &Path) -> io::Result<String> {
    let inner = path
        .strip_prefix(root)
        .map_err(|_| invalid(format!("{} is outside {}", path.display(), root.display())))?;
    let mut parts = Vec::new();
    for component in inner.components() {
        match component {
            Component::Normal(part) => parts.push(
                part.to_str()
                    .ok_or_else(|| invalid(format!("{} is not a UTF-8 path", path.display())))?,
            ),
            _ => return Err(invalid(format!("unexpected path {}", path.display()))),
        }
    }
    Ok(parts.join("/"))
}

fn read_regular(path: &Path, metadata: &fs::Metadata, fallback: bool) -> io::Result<File> {
    let bytes = fs::read(path)
        .map_err(|error| context(&error, &format!("cannot read {}", path.display())))?;
    Ok(File {
        bytes,
        executable: is_executable(metadata, fallback),
    })
}

fn unsupported(path: &Path, metadata: &fs::Metadata) -> io::Error {
    let what = if metadata.file_type().is_symlink() {
        "a symlink"
    } else {
        "a special file"
    };
    invalid(format!(
        "{} is {what}; Litze can only add regular files",
        path.display()
    ))
}

/// Reads a base path directly, so a tracked file is never lost to ignore
/// rules. Returns `None` when the file is gone. Never follows symlinks.
pub(super) fn read_tracked(root: &Path, path: &str, fallback: bool) -> io::Result<Option<File>> {
    validate(path)?;
    let mut current = root.to_path_buf();
    let mut components = path.split('/').peekable();
    while let Some(component) = components.next() {
        current.push(component);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(context(&error, &current.display().to_string())),
        };
        let kind = metadata.file_type();
        if kind.is_symlink() {
            return Err(unsupported(&current, &metadata));
        }
        if components.peek().is_some() {
            if !kind.is_dir() {
                return Ok(None);
            }
        } else if kind.is_file() {
            return read_regular(&current, &metadata, fallback).map(Some);
        } else if kind.is_dir() {
            return Err(invalid(format!("{path} was a file and is now a directory")));
        } else {
            return Err(unsupported(&current, &metadata));
        }
    }
    Ok(None)
}

/// Reads an agent workspace: every file not excluded by the workspace's own
/// `.gitignore` files, plus every path of `base` that still exists even if
/// ignored. Missing base paths are deletions. The base's `links` must be
/// unchanged. Refuses other symlinks, special files and `.git` entries
/// instead of skipping them.
pub(super) fn scan(root: &Path, base: &Tree, links: &Links) -> io::Result<Tree> {
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(invalid(format!(
            "{} must be a real directory",
            root.display()
        )));
    }
    links::verify(root, links)?;
    let walker = ignore::WalkBuilder::new(root)
        .standard_filters(false)
        .git_ignore(true)
        .require_git(false)
        .follow_links(false)
        .build();
    let mut tree = Tree::new();
    for entry in walker {
        let entry = entry.map_err(|error| {
            io::Error::other(format!("cannot scan {}: {error}", root.display()))
        })?;
        if entry.depth() == 0 {
            continue;
        }
        let path = relative(root, entry.path())?;
        validate(&path)?;
        let metadata = entry.metadata().map_err(|error| {
            io::Error::other(format!(
                "cannot inspect {}: {error}",
                entry.path().display()
            ))
        })?;
        let kind = metadata.file_type();
        if kind.is_dir() || (kind.is_symlink() && links.contains_key(&path)) {
            continue;
        }
        if !kind.is_file() {
            return Err(unsupported(entry.path(), &metadata));
        }
        let fallback = base.get(&path).is_some_and(|file| file.executable);
        let file = read_regular(entry.path(), &metadata, fallback)?;
        tree.insert(path, file);
    }
    for (path, file) in base {
        if tree.contains_key(path) {
            continue;
        }
        if let Some(found) = read_tracked(root, path, file.executable)? {
            tree.insert(path.clone(), found);
        }
    }
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(bytes: &[u8], executable: bool) -> File {
        File {
            bytes: bytes.to_vec(),
            executable,
        }
    }

    fn tree(files: &[(&str, &[u8], bool)]) -> Tree {
        files
            .iter()
            .map(|(path, bytes, executable)| ((*path).to_owned(), file(bytes, *executable)))
            .collect()
    }

    /// Runs git for fixtures, isolated from the user's commit settings.
    fn fixture_git(dir: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
        let mut all = vec![
            "-c",
            "user.name=Litze Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
        ];
        all.extend_from_slice(args);
        run_git(dir, &all)
    }

    /// A repository with one commit holding `files`.
    fn repository(dir: &Path, files: &Tree) -> io::Result<()> {
        materialize(dir, files, &Links::new())?;
        fixture_git(dir, &["init", "-q"])?;
        fixture_git(dir, &["add", "-A"])?;
        fixture_git(dir, &["commit", "-q", "--no-verify", "-m", "fixture"])?;
        Ok(())
    }

    fn error_text(result: io::Result<impl std::fmt::Debug>) -> String {
        match result {
            Ok(value) => format!("unexpected success: {value:?}"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn validate_accepts_plain_relative_paths() {
        for path in [
            "a",
            "a/b.txt",
            ".github/workflows/ci.yml",
            "dir/.gitignore",
            "x y/z",
        ] {
            assert!(validate(path).is_ok(), "{path}");
        }
    }

    #[test]
    fn validate_rejects_unsafe_paths() {
        for path in [
            "",
            "/a",
            "a/",
            "a//b",
            ".",
            "./a",
            "a/..",
            "a/../b",
            ".git",
            ".git/config",
            "x/.GIT/y",
            "a\\b",
            "a\nb",
            "a\0b",
        ] {
            assert!(validate(path).is_err(), "{path:?}");
        }
    }

    #[test]
    fn materialize_and_scan_round_trip() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        let files = tree(&[
            ("README.md", b"hello\n", false),
            ("bin/run", b"#!/bin/sh\n", true),
            ("deep/a/b/c.bin", &[0, 159, 255, b'\n', 13], false),
            ("empty", b"", false),
        ]);
        materialize(&root, &files, &Links::new())?;
        assert_eq!(scan(&root, &files, &Links::new())?, files);
        Ok(())
    }

    #[test]
    fn materialize_refuses_existing_directory() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let result = materialize(temp.path(), &tree(&[("a", b"a", false)]), &Links::new());
        assert_eq!(
            result.err().map(|error| error.kind()),
            Some(io::ErrorKind::AlreadyExists)
        );
        Ok(())
    }

    #[test]
    fn materialize_refuses_unsafe_paths() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        assert!(materialize(&root, &tree(&[("../escape", b"x", false)]), &Links::new()).is_err());
        assert!(!temp.path().join("escape").exists());
        Ok(())
    }

    #[test]
    fn scan_reports_edits_additions_and_deletions() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        let base = tree(&[
            ("keep", b"1", false),
            ("edit", b"old", false),
            ("gone/x", b"x", false),
        ]);
        materialize(&root, &base, &Links::new())?;
        fs::write(root.join("edit"), b"new")?;
        fs::remove_dir_all(root.join("gone"))?;
        fs::write(root.join("added"), b"+")?;
        let expected = tree(&[
            ("added", b"+", false),
            ("edit", b"new", false),
            ("keep", b"1", false),
        ]);
        assert_eq!(scan(&root, &base, &Links::new())?, expected);
        Ok(())
    }

    #[test]
    fn scan_skips_ignored_new_files_but_keeps_tracked_ones() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        let base = tree(&[
            (".gitignore", b"target/\n*.log\n", false),
            ("target/tracked.txt", b"t", false),
            ("keep.log", b"k", false),
        ]);
        materialize(&root, &base, &Links::new())?;
        fs::write(root.join("target/build.o"), b"o")?;
        fs::write(root.join("new.log"), b"n")?;
        fs::create_dir(root.join("sub"))?;
        fs::write(root.join("sub/.gitignore"), b"local\n")?;
        fs::write(root.join("sub/local"), b"l")?;
        fs::write(root.join("sub/kept"), b"s")?;
        let mut expected = base.clone();
        expected.insert("sub/.gitignore".to_owned(), file(b"local\n", false));
        expected.insert("sub/kept".to_owned(), file(b"s", false));
        assert_eq!(scan(&root, &base, &Links::new())?, expected);
        Ok(())
    }

    #[test]
    fn scan_refuses_git_directories() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        materialize(&root, &tree(&[("a", b"a", false)]), &Links::new())?;
        fs::create_dir(root.join(".git"))?;
        assert!(error_text(scan(&root, &Tree::new(), &Links::new())).contains(".git"));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn scan_tracks_executable_bits_and_refuses_symlinks() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        let base = tree(&[("tool", b"#!/bin/sh\n", false), ("dir/f", b"f", false)]);
        materialize(&root, &base, &Links::new())?;
        fs::set_permissions(root.join("tool"), fs::Permissions::from_mode(0o755))?;
        assert_eq!(
            scan(&root, &base, &Links::new())?
                .get("tool")
                .map(|f| f.executable),
            Some(true)
        );

        std::os::unix::fs::symlink("tool", root.join("link"))?;
        assert!(error_text(scan(&root, &base, &Links::new())).contains("symlink"));
        fs::remove_file(root.join("link"))?;

        // A tracked path behind an ignored, symlinked directory is still refused.
        fs::write(root.join(".gitignore"), b"dir\n")?;
        fs::remove_dir_all(root.join("dir"))?;
        std::os::unix::fs::symlink(temp.path(), root.join("dir"))?;
        assert!(error_text(scan(&root, &base, &Links::new())).contains("symlink"));
        Ok(())
    }

    #[test]
    fn head_snapshot_and_borrow_read_committed_bytes() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let repo = temp.path().join("repo");
        let files = tree(&[
            ("a.txt", b"line\r\nnext", false),
            ("bin/tool", b"#!/bin/sh\necho\n", cfg!(unix)),
            ("data/blob.bin", &[0, 1, 2, 255, b'\n'], false),
            ("empty", b"", false),
        ]);
        repository(&repo, &files)?;
        let commit = head(&repo)?;
        let expected = String::from_utf8_lossy(&fixture_git(&repo, &["rev-parse", "HEAD"])?)
            .trim()
            .to_owned();
        assert_eq!(commit, expected);

        // Uncommitted edits do not leak into the snapshot.
        fs::write(repo.join("a.txt"), b"dirty")?;
        fs::write(repo.join("untracked"), b"secret")?;
        assert_eq!(snapshot(&repo, &commit)?, (files.clone(), Links::new()));

        let (borrowed_commit, borrowed) = borrow(&repo, "data/blob.bin")?;
        assert_eq!(borrowed_commit, commit);
        assert_eq!(Some(&borrowed), files.get("data/blob.bin"));
        assert!(borrow(&repo, "data").is_err());
        assert!(borrow(&repo, "missing").is_err());
        assert!(borrow(&repo, "untracked").is_err());
        assert!(borrow(&repo, "../repo/a.txt").is_err());
        Ok(())
    }

    #[test]
    fn head_requires_repository_root_and_commit() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let repo = temp.path().join("repo");
        repository(&repo, &tree(&[("dir/file", b"x", false)]))?;
        assert!(error_text(head(&repo.join("dir"))).contains("not the root"));

        let fresh = temp.path().join("fresh");
        fs::create_dir(&fresh)?;
        fixture_git(&fresh, &["init", "-q"])?;
        assert!(error_text(head(&fresh)).contains("no commit"));
        assert!(snapshot(&repo, "HEAD").is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn snapshot_separates_symlinks_and_refuses_unsafe_ones() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let repo = temp.path().join("repo");
        let files = tree(&[("a", b"a", false), ("z", b"z", true)]);
        // Sorts between the files, so blobs must still match their paths.
        let links = Links::from([("link".to_owned(), "a".to_owned())]);
        materialize(&repo, &files, &links)?;
        fixture_git(&repo, &["init", "-q"])?;
        fixture_git(&repo, &["add", "-A"])?;
        fixture_git(&repo, &["commit", "-q", "--no-verify", "-m", "fixture"])?;
        assert_eq!(snapshot(&repo, &head(&repo)?)?, (files, links));
        assert!(error_text(borrow(&repo, "link")).contains("symlink"));

        std::os::unix::fs::symlink("../outside", repo.join("out"))?;
        fixture_git(&repo, &["add", "-A"])?;
        fixture_git(&repo, &["commit", "-q", "--no-verify", "-m", "unsafe"])?;
        assert!(error_text(snapshot(&repo, &head(&repo)?)).contains("leaves the project"));
        Ok(())
    }

    #[test]
    fn read_blob_parses_batch_output() -> io::Result<()> {
        let id = "0123456789abcdef0123456789abcdef01234567";
        let mut output = format!("{id} blob 3\n").into_bytes();
        output.extend_from_slice(b"a\nb\n");
        let mut reader = io::Cursor::new(output);
        assert_eq!(read_blob(&mut reader, id)?, b"a\nb");
        let mut missing = io::Cursor::new(format!("{id} missing\n").into_bytes());
        assert!(read_blob(&mut missing, id).is_err());
        Ok(())
    }
}
