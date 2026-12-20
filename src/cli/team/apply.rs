//! Turns two trees into a Git patch and brings a reviewed result back to the
//! original checkout.
//!
//! The patch is built in a private, temporary Git repository with its own
//! configuration, so the user's settings cannot change its format. Applying
//! first checks every affected path in the index and the working tree, lets
//! `git apply --check` test the whole patch, then applies it without staging
//! and verifies the written bytes and modes.
//!
//! Limits: nobody may write to the checkout while `apply` runs. Git refuses a
//! patch that does not apply cleanly before it writes anything, but a crash or
//! power loss during `git apply` can leave some files written. Paths whose Git
//! attributes would convert content (filters, `ident`, encodings, CRLF line
//! endings) are refused instead of converted.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use super::files::{head, validate};
use super::{File, Tree};

/// Returns a `git apply -p1` patch that turns `base` into `result`.
///
/// It covers added, removed, edited and binary files and executable-bit
/// changes. Equal trees give an empty patch.
pub(super) fn patch(commit: &str, base: &Tree, result: &Tree) -> io::Result<Vec<u8>> {
    // The full validated commit ID also identifies the object format.
    let format = if commit.len() == 64 { "sha256" } else { "sha1" };
    build_patch(base, result, format)
}

/// Applies `result` to the checkout at `repo`, which must be at `commit` and
/// hold exactly `base` at every path the review changes.
///
/// Unrelated edits stay as they are and nothing is staged or committed.
pub(super) fn apply(repo: &Path, commit: &str, base: &Tree, result: &Tree) -> io::Result<()> {
    let current = head(repo)?;
    if current != commit {
        return Err(io::Error::other(format!(
            "the checkout is at {current}, but the review starts from {commit}; \
             check out {commit} and run apply again"
        )));
    }
    let changed = changed_paths(base, result);
    if changed.is_empty() {
        return Ok(());
    }
    for path in &changed {
        validate(path)?;
    }
    check_shapes(&changed, base, result)?;
    check_index(repo, commit, &changed)?;
    check_attributes(repo, &changed, base, result)?;
    for path in &changed {
        check_path(repo, path, base.get(*path))?;
    }

    let patch = patch(commit, base, result)?;
    apply_patch(repo, &patch, true).map_err(|err| {
        io::Error::other(format!(
            "the reviewed changes do not apply, nothing was changed: {err}"
        ))
    })?;
    apply_patch(repo, &patch, false).map_err(|err| {
        io::Error::other(format!(
            "git apply failed; inspect `git status` before retrying: {err}"
        ))
    })?;
    for path in &changed {
        check_path(repo, path, result.get(*path)).map_err(|err| {
            io::Error::other(format!(
                "git apply finished, but {err} compared with the review; \
                 inspect `git status` and `git diff`"
            ))
        })?;
    }
    Ok(())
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
fn apply_patch(repo: &Path, patch: &[u8], check_only: bool) -> io::Result<()> {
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
    if check_only {
        command.arg("--check");
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn file(bytes: &[u8], executable: bool) -> File {
        File {
            bytes: bytes.to_vec(),
            executable,
        }
    }

    fn tree(entries: &[(&str, File)]) -> Tree {
        entries
            .iter()
            .map(|(path, file)| ((*path).to_string(), file.clone()))
            .collect()
    }

    fn base() -> Tree {
        tree(&[
            ("keep.txt", file(b"same\n", false)),
            ("edit.txt", file(b"one\ntwo\n", false)),
            ("gone.txt", file(b"bye\n", false)),
            ("run.sh", file(b"echo\n", false)),
            ("bin.dat", file(&[0, 1, 2, 255, 13, 10], false)),
        ])
    }

    fn result() -> Tree {
        tree(&[
            ("keep.txt", file(b"same\n", false)),
            ("edit.txt", file(b"one\nTWO\n", false)),
            ("run.sh", file(b"echo\n", true)),
            ("bin.dat", file(&[0, 1, 3, 255], false)),
            ("new/dir/added.txt", file(b"hi", false)),
        ])
    }

    /// Runs Git in a test fixture without the developer's configuration.
    fn git(dir: &Path, args: &[&str]) -> io::Result<String> {
        let mut command = git_command(dir);
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Litze Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args);
        text(output(command, b"")?)
    }

    fn write(root: &Path, path: &str, file: &File) -> io::Result<()> {
        let target = root.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, &file.bytes)?;
        set_executable(&target, file.executable)
    }

    #[cfg(unix)]
    fn set_executable(path: &Path, executable: bool) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }

    #[cfg(not(unix))]
    fn set_executable(_path: &Path, _executable: bool) -> io::Result<()> {
        Ok(())
    }

    /// A repository whose only commit holds `files`.
    fn repo(files: &Tree) -> io::Result<(tempfile::TempDir, String)> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        git(root, &["init", "--quiet"])?;
        for (path, file) in files {
            write(root, path, file)?;
        }
        git(root, &["add", "--all"])?;
        git(root, &["commit", "--quiet", "--allow-empty", "-m", "base"])?;
        let commit = git(root, &["rev-parse", "HEAD"])?.trim().to_string();
        Ok((temp, commit))
    }

    fn fails_with(found: io::Result<()>, needle: &str) -> bool {
        found.is_err_and(|err| err.to_string().contains(needle))
    }

    #[test]
    fn patch_is_empty_for_equal_trees() -> io::Result<()> {
        assert_eq!(patch(&"a".repeat(40), &base(), &base())?, Vec::<u8>::new());
        Ok(())
    }

    #[test]
    fn patch_describes_every_kind_of_change() -> io::Result<()> {
        let found = patch(&"a".repeat(40), &base(), &result())?;
        let found = String::from_utf8_lossy(&found);
        for expected in [
            "diff --git a/new/dir/added.txt b/new/dir/added.txt",
            "new file mode 100644",
            "diff --git a/gone.txt b/gone.txt",
            "deleted file mode 100644",
            "old mode 100644",
            "new mode 100755",
            "GIT binary patch",
            "+TWO",
            "\\ No newline at end of file",
        ] {
            assert!(found.contains(expected), "missing {expected:?} in\n{found}");
        }
        assert!(!found.contains("keep.txt"));
        Ok(())
    }

    #[test]
    fn apply_writes_exact_result_and_keeps_unrelated_edits() -> io::Result<()> {
        let (temp, commit) = repo(&base())?;
        let root = temp.path();
        fs::write(root.join("keep.txt"), "local\n")?;
        fs::write(root.join("notes.txt"), "untracked\n")?;

        apply(root, &commit, &base(), &result())?;

        for (path, file) in result() {
            if path != "keep.txt" {
                check_path(root, &path, Some(&file))?;
            }
        }
        check_path(root, "gone.txt", None)?;
        assert_eq!(fs::read(root.join("keep.txt"))?, b"local\n");
        assert_eq!(fs::read(root.join("notes.txt"))?, b"untracked\n");
        assert_eq!(git(root, &["diff", "--cached", "--name-only"])?, "");
        assert_eq!(git(root, &["rev-parse", "HEAD"])?.trim(), commit);
        Ok(())
    }

    #[test]
    fn apply_refuses_an_edited_path_and_changes_nothing() -> io::Result<()> {
        let (temp, commit) = repo(&base())?;
        let root = temp.path();
        fs::write(root.join("edit.txt"), "mine\n")?;

        assert!(fails_with(
            apply(root, &commit, &base(), &result()),
            "edit.txt"
        ));
        assert_eq!(fs::read(root.join("edit.txt"))?, b"mine\n");
        check_path(root, "gone.txt", base().get("gone.txt"))?;
        check_path(root, "new/dir/added.txt", None)?;
        Ok(())
    }

    #[test]
    fn apply_refuses_a_staged_change() -> io::Result<()> {
        let (temp, commit) = repo(&base())?;
        let root = temp.path();
        git(root, &["rm", "--cached", "--quiet", "gone.txt"])?;

        assert!(fails_with(
            apply(root, &commit, &base(), &result()),
            "staged"
        ));
        check_path(root, "edit.txt", base().get("edit.txt"))?;
        Ok(())
    }

    #[test]
    fn apply_refuses_an_untracked_file_at_an_added_path() -> io::Result<()> {
        let (temp, commit) = repo(&base())?;
        let root = temp.path();
        write(root, "new/dir/added.txt", &file(b"hi", false))?;

        assert!(fails_with(
            apply(root, &commit, &base(), &result()),
            "new/dir/added.txt already exists"
        ));
        check_path(root, "edit.txt", base().get("edit.txt"))?;
        Ok(())
    }

    #[test]
    fn apply_refuses_another_head() -> io::Result<()> {
        let (temp, _) = repo(&base())?;
        let other = "0".repeat(40);
        assert!(fails_with(
            apply(temp.path(), &other, &base(), &result()),
            &other
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn apply_refuses_a_symlinked_parent() -> io::Result<()> {
        let (temp, commit) = repo(&base())?;
        let outside = tempfile::tempdir()?;
        std::os::unix::fs::symlink(outside.path(), temp.path().join("new"))?;

        assert!(fails_with(
            apply(temp.path(), &commit, &base(), &result()),
            "not a plain directory"
        ));
        assert!(fs::read_dir(outside.path())?.next().is_none());
        Ok(())
    }

    #[test]
    fn apply_refuses_converting_attributes() -> io::Result<()> {
        let mut base = base();
        base.insert(
            ".gitattributes".to_string(),
            file(b"edit.txt filter=secret\n", false),
        );
        let mut result = result();
        result.insert(
            ".gitattributes".to_string(),
            file(b"edit.txt filter=secret\n", false),
        );
        let (temp, commit) = repo(&base)?;

        assert!(fails_with(
            apply(temp.path(), &commit, &base, &result),
            "filter=secret"
        ));
        Ok(())
    }

    #[test]
    fn file_and_directory_swaps_are_refused() {
        let flat = tree(&[("x", file(b"a", false))]);
        let nested = tree(&[("x/y", file(b"a", false))]);
        let changed = changed_paths(&flat, &nested);
        assert!(check_shapes(&changed, &flat, &nested).is_err());
        assert!(check_shapes(&changed, &nested, &flat).is_err());
        let edited = tree(&[("x", file(b"b", false))]);
        assert!(check_shapes(&changed_paths(&flat, &edited), &flat, &edited).is_ok());
    }
}
