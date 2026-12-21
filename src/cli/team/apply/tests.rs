use super::*;

const IDENTITY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Applies with a throwaway metadata directory.
fn apply(repo: &Path, commit: &str, base: &Tree, result: &Tree) -> io::Result<()> {
    let meta = tempfile::tempdir()?;
    apply_review(
        repo,
        commit,
        base,
        result,
        meta.path(),
        "r1",
        IDENTITY,
        false,
    )
}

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

// ---------------------------------------------------------------------------
// Interruption and recovery

const CHILD_REPO: &str = "LITZE_TEST_CHILD_REPO";
const CHILD_META: &str = "LITZE_TEST_CHILD_META";

/// The base with a nested file the result deletes, so a directory empties.
fn crash_base() -> Tree {
    let mut tree = base();
    tree.insert("old/only.txt".to_string(), file(b"last\n", false));
    tree
}

fn crash_result() -> Tree {
    result()
}

/// A checkout at the crash base with an unrelated edit, an untracked file
/// and an unrelated staged addition, plus an empty metadata directory.
fn scene() -> io::Result<(tempfile::TempDir, tempfile::TempDir, String)> {
    let (temp, commit) = repo(&crash_base())?;
    let root = temp.path();
    fs::write(root.join("keep.txt"), "local\n")?;
    fs::write(root.join("notes.txt"), "untracked\n")?;
    fs::write(root.join("staged.txt"), "staged\n")?;
    git(root, &["add", "staged.txt"])?;
    Ok((temp, tempfile::tempdir()?, commit))
}

fn run(root: &Path, meta: &Path, commit: &str, review: &str, recover: bool) -> io::Result<()> {
    apply_review(
        root,
        commit,
        &crash_base(),
        &crash_result(),
        meta,
        review,
        IDENTITY,
        recover,
    )
}

fn pending(meta: &Path) -> bool {
    journal::path(meta).exists()
}

/// Every reviewed path is at its base or its result.
fn consistent(root: &Path) -> bool {
    let (old, new) = (crash_base(), crash_result());
    changed_paths(&old, &new).iter().all(|path| {
        check_path(root, path, new.get(*path)).is_ok()
            || check_path(root, path, old.get(*path)).is_ok()
    })
}

fn temp_files(dir: &Path, found: &mut Vec<String>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        if entry.file_type()?.is_dir() {
            temp_files(&entry.path(), found)?;
        } else if name.starts_with(".litze-apply-") {
            found.push(entry.path().display().to_string());
        }
    }
    Ok(())
}

/// The review is fully applied, unrelated state is intact and the journal
/// is gone.
fn assert_done(root: &Path, meta: &Path, index: &str) -> io::Result<()> {
    let (old, new) = (crash_base(), crash_result());
    for path in changed_paths(&old, &new) {
        check_path(root, path, new.get(path))?;
    }
    assert!(!pending(meta), "journal remains");
    assert!(!root.join("old").exists(), "emptied directory remains");
    assert_eq!(fs::read(root.join("keep.txt"))?, b"local\n");
    assert_eq!(fs::read(root.join("notes.txt"))?, b"untracked\n");
    assert_eq!(
        git(root, &["diff", "--cached", "--name-only"])?,
        "staged.txt\n"
    );
    assert_eq!(git(root, &["ls-files", "--stage"])?, index);
    let mut temps = Vec::new();
    temp_files(root, &mut temps)?;
    assert!(temps.is_empty(), "temporary files remain: {temps:?}");
    Ok(())
}

/// Runs a fresh apply in a child test process that kills itself at
/// checkpoint `at`. Does nothing unless the parent test set it up.
#[test]
#[ignore = "child process of killed_apply_recovers_from_every_checkpoint"]
fn killed_child() -> io::Result<()> {
    let (Ok(root), Ok(meta)) = (std::env::var(CHILD_REPO), std::env::var(CHILD_META)) else {
        return Ok(());
    };
    let root = Path::new(&root);
    let commit = head(root)?;
    run(root, Path::new(&meta), &commit, "r1", false)
}

#[cfg(unix)]
enum Outcome {
    Killed,
    Finished,
}

#[cfg(unix)]
fn run_child(root: &Path, meta: &Path, at: usize) -> io::Result<Outcome> {
    use std::os::unix::process::ExitStatusExt;
    let module = module_path!();
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    let status = Command::new(std::env::current_exe()?)
        .args([
            &format!("{module}::killed_child"),
            "--exact",
            "--ignored",
            "--test-threads=1",
            "--quiet",
        ])
        .env(CHILD_REPO, root)
        .env(CHILD_META, meta)
        .env(replace::hooks::KILL_AT, at.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    match (status.success(), status.signal()) {
        (true, _) => Ok(Outcome::Finished),
        (false, Some(9)) => Ok(Outcome::Killed),
        _ => Err(io::Error::other(format!(
            "the child apply failed at checkpoint {at}: {status}"
        ))),
    }
}

#[cfg(unix)]
#[test]
fn killed_apply_recovers_from_every_checkpoint() -> io::Result<()> {
    let changed = changed_paths(&crash_base(), &crash_result()).len();
    let mut kills = 0;
    for at in 0.. {
        let (temp, meta, commit) = scene()?;
        let (root, meta) = (temp.path(), meta.path());
        let index = git(root, &["ls-files", "--stage"])?;
        if let Outcome::Finished = run_child(root, meta, at)? {
            assert_done(root, meta, &index)?;
            break;
        }
        kills += 1;
        assert!(pending(meta), "no journal after a kill at checkpoint {at}");
        assert!(consistent(root), "a path is torn after a kill at {at}");
        assert!(
            fails_with(run(root, meta, &commit, "r1", false), "recover"),
            "apply must refuse while a journal is pending"
        );
        run(root, meta, &commit, "r1", true)?;
        assert_done(root, meta, &index)?;
    }
    // The journal, a temporary file and a rename per write, one removal per
    // deletion and the final verification.
    assert!(
        kills > changed + 2,
        "only {kills} checkpoints for {changed} paths"
    );
    Ok(())
}

#[test]
fn a_failure_before_any_change_leaves_no_journal() -> io::Result<()> {
    let (temp, meta, commit) = scene()?;
    let (root, meta) = (temp.path(), meta.path());
    replace::hooks::fail_at(Some(0));
    let found = run(root, meta, &commit, "r1", false);
    replace::hooks::fail_at(None);
    assert!(fails_with(found, "nothing was changed"));
    assert!(!pending(meta));
    for (path, file) in crash_base() {
        if path != "keep.txt" {
            check_path(root, &path, Some(&file))?;
        }
    }
    let index = git(root, &["ls-files", "--stage"])?;
    run(root, meta, &commit, "r1", false)?;
    assert_done(root, meta, &index)
}

#[test]
fn a_failure_midway_keeps_the_journal_for_recover_only() -> io::Result<()> {
    let (temp, meta, commit) = scene()?;
    let (root, meta) = (temp.path(), meta.path());
    let index = git(root, &["ls-files", "--stage"])?;
    // Checkpoints: 0 journal, 1-2 bin.dat, 3 the temporary edit.txt.
    replace::hooks::fail_at(Some(3));
    let found = run(root, meta, &commit, "r1", false);
    replace::hooks::fail_at(None);
    assert!(fails_with(found, "litze recover SESSION r1"));
    assert!(pending(meta));
    check_path(root, "bin.dat", crash_result().get("bin.dat"))?;
    check_path(root, "edit.txt", crash_base().get("edit.txt"))?;

    assert!(fails_with(
        run(root, meta, &commit, "r1", false),
        "interrupted"
    ));
    assert!(fails_with(run(root, meta, &commit, "r2", true), "not r2"));
    let other = "f".repeat(64);
    assert!(fails_with(
        apply_review(
            root,
            &commit,
            &crash_base(),
            &crash_result(),
            meta,
            "r1",
            &other,
            true
        ),
        "not r1"
    ));
    let mut changed = crash_result();
    changed.insert("edit.txt".to_string(), file(b"else\n", false));
    assert!(fails_with(
        apply_review(
            root,
            &commit,
            &crash_base(),
            &changed,
            meta,
            "r1",
            IDENTITY,
            true
        ),
        "does not match"
    ));
    assert!(fails_with(
        apply_review(
            root,
            &commit,
            &crash_base(),
            &crash_result(),
            meta,
            "r1",
            "abc",
            true
        ),
        "64 lowercase hex"
    ));
    assert!(pending(meta));

    run(root, meta, &commit, "r1", true)?;
    assert_done(root, meta, &index)
}

#[test]
fn recover_refuses_third_party_changes_and_changes_nothing() -> io::Result<()> {
    let (temp, meta, commit) = scene()?;
    let (root, meta) = (temp.path(), meta.path());
    let index = git(root, &["ls-files", "--stage"])?;
    replace::hooks::fail_at(Some(3));
    let _ = run(root, meta, &commit, "r1", false);
    replace::hooks::fail_at(None);

    // A pending path with other content, and a finished one changed again.
    fs::write(root.join("edit.txt"), "someone else\n")?;
    assert!(fails_with(run(root, meta, &commit, "r1", true), "edit.txt"));
    assert_eq!(fs::read(root.join("edit.txt"))?, b"someone else\n");
    check_path(root, "gone.txt", crash_base().get("gone.txt"))?;
    assert!(pending(meta));
    fs::write(root.join("edit.txt"), "one\ntwo\n")?;

    fs::write(root.join("bin.dat"), "partial")?;
    assert!(fails_with(run(root, meta, &commit, "r1", true), "bin.dat"));
    check_path(root, "gone.txt", crash_base().get("gone.txt"))?;
    write(root, "bin.dat", &file(&[0, 1, 3, 255], false))?;

    run(root, meta, &commit, "r1", true)?;
    assert_done(root, meta, &index)
}

#[test]
fn recover_needs_a_pending_apply() -> io::Result<()> {
    let (temp, meta, commit) = scene()?;
    assert!(fails_with(
        run(temp.path(), meta.path(), &commit, "r1", true),
        "nothing to recover"
    ));
    check_path(temp.path(), "edit.txt", crash_base().get("edit.txt"))?;
    Ok(())
}

#[test]
fn apply_refuses_a_file_at_a_temporary_path() -> io::Result<()> {
    let (temp, meta, commit) = scene()?;
    let root = temp.path();
    let name = format!(
        ".litze-apply-{}-1.tmp",
        IDENTITY.get(..16).unwrap_or_default()
    );
    fs::write(root.join(&name), "mine")?;
    assert!(fails_with(
        run(root, meta.path(), &commit, "r1", false),
        "temporary path"
    ));
    assert!(!pending(meta.path()));
    assert_eq!(fs::read(root.join(&name))?, b"mine");
    Ok(())
}

#[test]
fn failed_exclusive_create_leaves_foreign_temp_alone() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    fs::write(root.path().join("taken"), "mine")?;
    assert!(replace::write(root.path(), "dest", "taken", &file(b"new", false)).is_err());
    assert_eq!(fs::read(root.path().join("taken"))?, b"mine");
    Ok(())
}
