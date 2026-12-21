//! Turns two trees into a Git patch and brings a reviewed result back to the
//! original checkout, surviving an interrupted process.
//!
//! The patch is built in a private, temporary Git repository with its own
//! configuration, so the user's settings cannot change its format.
//!
//! Applying first checks every affected path in the index, its Git
//! attributes and the working tree, and lets `git apply --check` test the
//! whole patch. Only then does it save a journal (see `journal`) in the
//! session's metadata and change the checkout, one path at a time: a new or
//! edited file is written to a temporary file beside it and renamed into
//! place, so each path is always either at its base or at its result. It
//! never stages anything. After verifying every written byte and mode it
//! removes the journal.
//!
//! If the process dies, the journal stays. A later apply is refused, and
//! `litze recover` finishes exactly the journaled operation: it accepts each
//! path only at its base or its result, refuses anything else before
//! changing a file, and never rolls back.
//!
//! Limits: nobody may write to the checkout while `apply` or `recover` runs.
//! Each step is synced, but a file system that reorders or loses synced
//! writes can still break the guarantee. Paths whose Git attributes would
//! convert content (filters, `ident`, encodings, CRLF line endings) are
//! refused instead of converted. Directories that deletions leave empty are
//! removed, like `git apply` does.

mod journal;
mod replace;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use super::files::{head, validate};
use super::{File, Tree};
use journal::{Entry, Journal};

pub(super) fn pending_review(meta: &Path) -> io::Result<Option<(String, String)>> {
    let Some(journal) = journal::load(meta)? else {
        return Ok(None);
    };
    super::check_name("review", &journal.review)?;
    Ok(Some((journal.review, journal.identity)))
}

/// Returns a `git apply -p1` patch that turns `base` into `result`.
///
/// It covers added, removed, edited and binary files and executable-bit
/// changes. Equal trees give an empty patch.
pub(super) fn patch(commit: &str, base: &Tree, result: &Tree) -> io::Result<Vec<u8>> {
    // The full validated commit ID also identifies the object format.
    let format = if commit.len() == 64 { "sha256" } else { "sha1" };
    build_patch(base, result, format)
}

/// Applies the frozen review `review`, whose full identity is `identity`, to
/// the checkout at `repo`. The checkout must be at `commit` and every path
/// the review changes must hold exactly `old`; `new` is the reviewed result.
/// Both trees are sparse: they only hold paths the review touches.
///
/// `meta` is the session's private metadata directory, where the journal
/// lives. With `recover`, finishes the interrupted apply of this exact
/// review instead. Unrelated edits stay as they are and nothing is staged or
/// committed.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_review(
    repo: &Path,
    commit: &str,
    old: &Tree,
    new: &Tree,
    meta: &Path,
    review: &str,
    identity: &str,
    recover: bool,
) -> io::Result<()> {
    journal::check_identity(identity)?;
    let pending = journal::load(meta)?;
    if let (false, Some(pending)) = (recover, &pending) {
        return Err(io::Error::other(format!(
            "an apply of review {} (identity {}) was interrupted; finish it with \
             `litze recover SESSION {}` before applying again",
            pending.review,
            pending.short(),
            pending.review
        )));
    }
    let current = head(repo)?;
    if current != commit {
        return Err(io::Error::other(format!(
            "the checkout is at {current}, but the review starts from {commit}; \
             check out {commit} and run apply again"
        )));
    }
    let changed = changed_paths(old, new);
    for path in &changed {
        validate(path)?;
    }
    let plan = Journal::new(
        canonical(repo)?,
        commit,
        review,
        identity,
        entries(&changed, old, new, identity),
    );
    if recover {
        check_pending(pending, &plan, meta)?;
    } else if changed.is_empty() {
        return Ok(());
    }

    check_shapes(&changed, old, new)?;
    check_index(repo, commit, &changed)?;
    check_attributes(repo, &changed, old, new)?;
    let todo = if recover {
        check_progress(repo, &plan, old, new)?
    } else {
        check_start(repo, &plan, old)?;
        plan.paths.iter().collect()
    };
    if !todo.is_empty() {
        let subset = |tree: &Tree| -> Tree {
            todo.iter()
                .filter_map(|entry| tree.get_key_value(&entry.path))
                .map(|(path, file)| (path.clone(), file.clone()))
                .collect()
        };
        let patch = if todo.len() == changed.len() {
            patch(commit, old, new)?
        } else {
            patch(commit, &subset(old), &subset(new))?
        };
        check_patch(repo, &patch).map_err(|err| {
            io::Error::other(format!(
                "the reviewed changes do not apply, nothing was changed: {err}"
            ))
        })?;
    }

    if recover {
        for entry in &todo {
            if fs::symlink_metadata(repo.join(&entry.temp)).is_ok() {
                replace::remove_temp(repo, &entry.temp)?;
            }
        }
    } else {
        journal::save(meta, &plan)?;
    }
    let done = replace::checkpoint().and_then(|()| finish(repo, &todo, &plan, new));
    match done {
        Ok(()) => journal::clear(meta),
        Err(err) if !recover && untouched(repo, &plan, old) => {
            journal::clear(meta)?;
            Err(io::Error::other(format!(
                "applying review {review} failed and nothing was changed: {err}"
            )))
        }
        Err(err) => Err(io::Error::other(format!(
            "applying review {review} stopped after changing some files: {err}. \
             Fix the cause, then run `litze recover SESSION {review}` from this \
             repository to finish it; it changes only the reviewed paths"
        ))),
    }
}

/// Refuses to recover anything but the exact operation the journal records.
fn check_pending(pending: Option<Journal>, plan: &Journal, meta: &Path) -> io::Result<()> {
    let (review, commit, identity) = (&plan.review, &plan.commit, &plan.identity);
    let Some(pending) = pending else {
        return Err(io::Error::other(format!(
            "no interrupted apply is pending, so there is nothing to recover; \
             run `litze apply SESSION {review}` to apply it"
        )));
    };
    if pending.review != *review || pending.identity != *identity {
        return Err(io::Error::other(format!(
            "the interrupted apply is of review {} (identity {}), not {review}; \
             run `litze recover SESSION {}`",
            pending.review,
            pending.short(),
            pending.review
        )));
    }
    if pending != *plan {
        return Err(io::Error::other(format!(
            "the interrupted apply journal {} does not match review {review} in this \
             checkout at {commit}; nothing was changed",
            journal::path(meta).display()
        )));
    }
    Ok(())
}

/// Journal entries for the changed paths, each with its own temporary file.
fn entries(changed: &BTreeSet<&str>, old: &Tree, new: &Tree, identity: &str) -> Vec<Entry> {
    let tag = identity.get(..16).unwrap_or(identity);
    changed
        .iter()
        .enumerate()
        .map(|(number, path)| {
            let name = format!(".litze-apply-{tag}-{number}.tmp");
            let temp = match path.rsplit_once('/') {
                Some((dir, _)) => format!("{dir}/{name}"),
                None => name,
            };
            Entry {
                path: (*path).to_string(),
                old: old.get(*path).map(journal::digest),
                new: new.get(*path).map(journal::digest),
                temp,
            }
        })
        .collect()
}

fn canonical(repo: &Path) -> io::Result<String> {
    repo.canonicalize()?
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::other("the repository path is not valid UTF-8"))
}

/// Before a fresh apply: every path holds its base and no temporary file
/// is in the way.
fn check_start(repo: &Path, plan: &Journal, old: &Tree) -> io::Result<()> {
    let paths: BTreeSet<&str> = plan.paths.iter().map(|e| e.path.as_str()).collect();
    for entry in &plan.paths {
        check_path(repo, &entry.path, old.get(&entry.path))?;
        if paths.contains(entry.temp.as_str())
            || fs::symlink_metadata(repo.join(&entry.temp)).is_ok()
        {
            return Err(io::Error::other(format!(
                "apply needs the temporary path {}; move it away and run apply again",
                entry.temp
            )));
        }
    }
    Ok(())
}

/// During recovery: every path holds its base or its result, and leftover
/// temporary files are regular files. Returns the entries still to do.
fn check_progress<'a>(
    repo: &Path,
    plan: &'a Journal,
    old: &Tree,
    new: &Tree,
) -> io::Result<Vec<&'a Entry>> {
    let mut todo = Vec::new();
    let mut foreign = Vec::new();
    for entry in &plan.paths {
        if check_path(repo, &entry.path, new.get(&entry.path)).is_ok() {
            continue;
        }
        match check_path(repo, &entry.path, old.get(&entry.path)) {
            Ok(()) => todo.push(entry),
            Err(err) => foreign.push(format!("{}: {err}", entry.path)),
        }
        // A crash during write can leave a prefix. Never remove unrelated
        // bytes just because someone reused the reserved name afterwards.
        let temp = repo.join(&entry.temp);
        match fs::symlink_metadata(&temp) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
            Ok(meta) => {
                let belongs = match new.get(&entry.path) {
                    Some(file) if meta.is_file() && meta.len() <= file.bytes.len() as u64 => {
                        file.bytes.starts_with(&fs::read(&temp)?)
                    }
                    _ => false,
                };
                if !belongs {
                    foreign.push(format!(
                        "move the unexpected temporary file {} aside",
                        entry.temp
                    ));
                }
            }
        }
    }
    if foreign.is_empty() {
        return Ok(todo);
    }
    Err(io::Error::other(format!(
        "these reviewed paths are neither at the reviewed base nor at the result, \
         so something else changed them after the apply began: {}. \
         recover only finishes the interrupted apply and changed nothing; \
         restore those paths to the base or the result and run recover again",
        foreign.join("; ")
    )))
}

/// Changes every path in `todo`, then verifies the whole result.
fn finish(repo: &Path, todo: &[&Entry], plan: &Journal, new: &Tree) -> io::Result<()> {
    for entry in todo {
        match new.get(&entry.path) {
            Some(file) => replace::write(repo, &entry.path, &entry.temp, file)?,
            None => replace::delete(repo, &entry.path)?,
        }
    }
    for entry in &plan.paths {
        if entry.new.is_none() {
            replace::prune(repo, &entry.path);
        }
    }
    for entry in &plan.paths {
        check_path(repo, &entry.path, new.get(&entry.path)).map_err(|err| {
            io::Error::other(format!(
                "after writing, {err} compared with the review; inspect `git status` and `git diff`"
            ))
        })?;
    }
    replace::checkpoint()
}

/// Whether every path is still at its base and no temporary file remains.
fn untouched(repo: &Path, plan: &Journal, old: &Tree) -> bool {
    plan.paths.iter().all(|entry| {
        check_path(repo, &entry.path, old.get(&entry.path)).is_ok()
            && fs::symlink_metadata(repo.join(&entry.temp)).is_err()
    })
}

/// Paths whose content or executable bit differ between the trees.
fn changed_paths<'a>(base: &'a Tree, result: &'a Tree) -> BTreeSet<&'a str> {
    base.keys()
        .chain(result.keys())
        .filter(|path| base.get(*path) != result.get(*path))
        .map(String::as_str)
        .collect()
}

/// Refuses a change where a file becomes a directory or the other way round.
fn check_shapes(changed: &BTreeSet<&str>, base: &Tree, result: &Tree) -> io::Result<()> {
    for path in changed {
        let dir = format!("{path}/");
        for tree in [base, result] {
            let parent_is_file = path
                .match_indices('/')
                .filter_map(|(end, _)| path.get(..end))
                .any(|parent| tree.contains_key(parent));
            let is_dir = tree
                .range(dir.clone()..)
                .next()
                .is_some_and(|(key, _)| key.starts_with(&dir));
            if parent_is_file || is_dir {
                return Err(io::Error::other(format!(
                    "{path} changes between a file and a directory; apply that change by hand"
                )));
            }
        }
    }
    Ok(())
}

/// Refuses staged changes at affected paths, including staged additions.
fn check_index(repo: &Path, commit: &str, changed: &BTreeSet<&str>) -> io::Result<()> {
    let mut command = git_command(repo);
    command.args([
        "diff-index",
        "--cached",
        "--no-renames",
        "--name-only",
        "-z",
        commit,
        "--",
    ]);
    let staged: BTreeSet<String> = output(command, b"")?
        .split(|byte| *byte == 0)
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .filter(|path| {
            // The index can hold a file whose working copy was removed.
            // Neither side can put a file where the other needs a directory.
            let prefix = format!("{path}/");
            super::prefixes(path).any(|part| changed.contains(part))
                || changed
                    .range(prefix.as_str()..)
                    .next()
                    .is_some_and(|p| p.starts_with(&prefix))
        })
        .collect();
    if staged.is_empty() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "the index has staged changes to {}; unstage them with `git restore --staged -- PATH` \
         or commit them, then run apply again",
        staged.into_iter().collect::<Vec<_>>().join(", ")
    )))
}

/// Refuses paths whose Git attributes could make `git apply` convert bytes.
fn check_attributes(
    repo: &Path,
    changed: &BTreeSet<&str>,
    base: &Tree,
    result: &Tree,
) -> io::Result<()> {
    let mut input = Vec::new();
    for path in changed {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    let mut command = git_command(repo);
    command.args([
        "check-attr",
        "-z",
        "--stdin",
        "filter",
        "ident",
        "working-tree-encoding",
        "eol",
        "text",
        "crlf",
    ]);
    let found = output(command, &input)?;
    let mut fields = found
        .split(|byte| *byte == 0)
        .map(|field| String::from_utf8_lossy(field).into_owned());
    while let (Some(path), Some(attr), Some(value)) = (fields.next(), fields.next(), fields.next())
    {
        if value == "unspecified" || value == "unset" {
            continue;
        }
        let converts = match attr.as_str() {
            "filter" | "ident" | "working-tree-encoding" => true,
            "eol" if value == "crlf" => true,
            _ => {
                // Text handling only touches carriage returns. Git treats
                // `text=auto` content with a NUL byte as binary.
                let binary_auto = attr == "text" && value == "auto";
                [base.get(&path), result.get(&path)]
                    .into_iter()
                    .flatten()
                    .any(|file| {
                        file.bytes.contains(&b'\r')
                            && !(binary_auto && file.bytes.iter().take(8000).any(|b| *b == 0))
                    })
            }
        };
        if converts {
            return Err(io::Error::other(format!(
                "{path} has the Git attribute {attr}={value}, so Git could convert its bytes; \
                 litze applies exact bytes only, so copy this file by hand"
            )));
        }
    }
    Ok(())
}

/// Checks that `path` in the checkout holds exactly `expected`, or nothing,
/// and that each existing parent is a plain directory.
fn check_path(repo: &Path, path: &str, expected: Option<&File>) -> io::Result<()> {
    let mut dir = repo.to_path_buf();
    let mut parents = path.split('/').collect::<Vec<_>>();
    parents.pop();
    for part in parents {
        dir.push(part);
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "{} is not a plain directory",
                    dir.strip_prefix(repo).unwrap_or(&dir).display()
                )));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(err),
        }
    }

    let target = repo.join(path);
    match (fs::symlink_metadata(&target), expected) {
        (Err(err), None) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        (Err(err), Some(_)) if err.kind() == io::ErrorKind::NotFound => {
            Err(io::Error::other(format!("{path} is missing")))
        }
        (Err(err), _) => Err(err),
        (Ok(_), None) => Err(io::Error::other(format!("{path} already exists"))),
        (Ok(meta), Some(file)) => {
            if !meta.is_file() {
                Err(io::Error::other(format!("{path} is not a regular file")))
            } else if is_executable(&meta) != file.executable {
                Err(io::Error::other(format!(
                    "{path} has a different executable bit"
                )))
            } else {
                let actual = fs::read(&target)?;
                if actual == file.bytes {
                    Ok(())
                } else if actual.windows(2).any(|pair| pair == b"\r\n") {
                    Err(io::Error::other(format!(
                        "{path} differs from the expected bytes and contains CRLF. Check local edits and Git line ending settings (core.autocrlf and core.eol)"
                    )))
                } else {
                    Err(io::Error::other(format!(
                        "{path} has different content. Compare your edits with the saved patch"
                    )))
                }
            }
        }
    }
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

/// Runs `git apply` on the working tree only: no index, no 3-way merge, no
/// whitespace fixes and no line-ending conversion.
fn check_patch(repo: &Path, patch: &[u8]) -> io::Result<()> {
    let mut command = git_command(repo);
    command.args([
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.eol=lf",
        "-c",
        "core.safecrlf=false",
        "-c",
        "core.fileMode=true",
        "-c",
        "apply.ignoreWhitespace=no",
        "apply",
        "--whitespace=nowarn",
        "-p1",
    ]);
    command.arg("--check");
    output(command, patch)?;
    Ok(())
}

fn build_patch(base: &Tree, result: &Tree, format: &str) -> io::Result<Vec<u8>> {
    let changed = changed_paths(base, result);
    if changed.is_empty() {
        return Ok(Vec::new());
    }
    for path in &changed {
        validate(path)?;
    }
    let temp = tempfile::tempdir()?;
    let scratch = Scratch::new(temp.path(), format)?;
    let old = scratch.tree(base, &changed, "old")?;
    let new = scratch.tree(result, &changed, "new")?;
    let patch = scratch.git(
        &[
            "diff-tree",
            "-r",
            "-p",
            "--binary",
            "--full-index",
            "--no-renames",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            &old,
            &new,
        ],
        b"",
    )?;
    if patch.is_empty() {
        return Err(io::Error::other(
            "Git found no difference between two trees that differ",
        ));
    }
    Ok(patch)
}

/// A private Git repository that only stores the trees being compared. Its
/// configuration ignores the user's system and global settings.
struct Scratch<'a> {
    root: &'a Path,
}

impl<'a> Scratch<'a> {
    fn new(root: &'a Path, format: &str) -> io::Result<Self> {
        fs::create_dir(root.join("blobs"))?;
        let scratch = Self { root };
        let flag = format!("--object-format={format}");
        let mut args = vec!["init", "--quiet"];
        // Only pass the flag when needed so older Git keeps working.
        if format != "sha1" {
            args.push(&flag);
        }
        scratch.git(&args, b"")?;
        Ok(scratch)
    }

    fn command(&self) -> Command {
        let mut command = git_command(self.root);
        command
            .env("GIT_DIR", self.root.join("git"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", self.root)
            .env("XDG_CONFIG_HOME", self.root);
        command
    }

    fn git(&self, args: &[&str], input: &[u8]) -> io::Result<Vec<u8>> {
        let mut command = self.command();
        command.args(args);
        output(command, input)
    }

    /// Stores the changed paths of `tree` and returns the Git tree ID.
    fn tree(&self, tree: &Tree, changed: &BTreeSet<&str>, name: &str) -> io::Result<String> {
        let files: Vec<(&String, &File)> = tree
            .iter()
            .filter(|(path, _)| changed.contains(path.as_str()))
            .collect();
        let index = self.root.join(format!("index-{name}"));
        if !files.is_empty() {
            let mut blobs = Vec::new();
            for (number, (_, file)) in files.iter().enumerate() {
                let blob = format!("blobs/{name}-{number}");
                fs::write(self.root.join(&blob), &file.bytes)?;
                blobs.extend_from_slice(blob.as_bytes());
                blobs.push(b'\n');
            }
            let ids = text(self.git(
                &["hash-object", "-w", "--no-filters", "--stdin-paths"],
                &blobs,
            )?)?;
            let mut ids = ids.lines();
            let mut info = Vec::new();
            for (path, file) in &files {
                let id = ids
                    .next()
                    .ok_or_else(|| io::Error::other("git hash-object returned too few IDs"))?;
                let mode = if file.executable { "100755" } else { "100644" };
                info.extend_from_slice(format!("{mode} {id}\t{path}").as_bytes());
                info.push(0);
            }
            let mut command = self.command();
            command
                .env("GIT_INDEX_FILE", &index)
                .args(["update-index", "-z", "--index-info"]);
            output(command, &info)?;
        }
        let mut command = self.command();
        command.env("GIT_INDEX_FILE", &index).arg("write-tree");
        Ok(text(output(command, b"")?)?.trim().to_string())
    }
}

/// A Git command in `dir` that ignores Git variables from the environment,
/// such as `GIT_DIR` or `GIT_INDEX_FILE` set by a hook.
fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(dir);
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(|key| key.starts_with("GIT_")) {
            command.env_remove(key);
        }
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_LITERAL_PATHSPECS", "1");
    command
}

/// Runs `command` with `input` on stdin and returns stdout, or an error with
/// Git's message.
fn output(mut command: Command, input: &[u8]) -> io::Result<Vec<u8>> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let what = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let mut child = command
        .spawn()
        .map_err(|err| io::Error::other(format!("cannot run git {what}: {err}")))?;
    let stdin = child.stdin.take();
    let (written, finished) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || match stdin {
            Some(mut stdin) => stdin.write_all(input),
            None => Ok(()),
        });
        let finished = child.wait_with_output();
        (writer.join(), finished)
    });
    let finished = finished?;
    if !finished.status.success() {
        return Err(io::Error::other(format!(
            "git {what} failed: {}",
            String::from_utf8_lossy(&finished.stderr).trim()
        )));
    }
    written.map_err(|_| io::Error::other(format!("cannot send input to git {what}")))??;
    Ok(finished.stdout)
}

fn text(bytes: Vec<u8>) -> io::Result<String> {
    String::from_utf8(bytes).map_err(|_| io::Error::other("git printed invalid UTF-8"))
}
