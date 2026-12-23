//! End-to-end tests for the `litze` team workflow: `start`, `status`, `try`,
//! `diff` and `apply`, driven through the real binary against private Git
//! fixtures in temporary directories.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

type TestResult = Result<(), Box<dyn Error>>;

/// Isolate Git from the user's configuration and environment.
fn isolate(cmd: &mut Command, home: &Path) {
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        .env("HOME", home)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    session: PathBuf,
}

impl Fixture {
    /// A committed repository with a text file, an executable script, a file
    /// to delete and a `.gitignore` for generated output.
    fn new() -> Result<Self, Box<dyn Error>> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_path_buf();
        let repo = root.join("repo");
        fs::create_dir(&repo)?;
        let fixture = Self {
            session: root.join("sess"),
            repo,
            root,
            _tmp: tmp,
        };
        fixture.git(&fixture.repo, &["init", "-q"])?;
        write(&fixture.repo, "a.txt", "one\ntwo\nthree\n")?;
        write(&fixture.repo, "b.txt", "alpha\nbeta\n")?;
        write(&fixture.repo, "c.txt", "remove me\n")?;
        write(&fixture.repo, "dir/d.txt", "nested\n")?;
        write(&fixture.repo, ".gitignore", "target/\n")?;
        write(&fixture.repo, "run.sh", "#!/bin/sh\necho hi\n")?;
        make_executable(&fixture.repo.join("run.sh"))?;
        fixture.commit(&fixture.repo, "base")?;
        Ok(fixture)
    }

    fn git(&self, dir: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let mut cmd = Command::new("git");
        cmd.current_dir(dir).args(args);
        isolate(&mut cmd, &self.root);
        let out = cmd.output()?;
        if !out.status.success() {
            return Err(format!("git {args:?} failed: {}", text(&out.stderr)).into());
        }
        Ok(text(&out.stdout))
    }

    fn commit(&self, dir: &Path, message: &str) -> TestResult {
        self.git(dir, &["add", "-A"])?;
        self.git(dir, &["commit", "-q", "-m", message])?;
        Ok(())
    }

    fn litze(&self, cwd: &Path, args: &[&str]) -> Result<Output, Box<dyn Error>> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_litze"));
        cmd.current_dir(cwd).args(args);
        isolate(&mut cmd, &self.root);
        Ok(cmd.output()?)
    }

    /// Run a command that must succeed and return its stdout.
    fn ok(&self, cwd: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let out = self.litze(cwd, args)?;
        if !out.status.success() {
            return Err(format!(
                "litze {args:?} failed\nstdout: {}\nstderr: {}",
                text(&out.stdout),
                text(&out.stderr)
            )
            .into());
        }
        Ok(text(&out.stdout))
    }

    /// Run a command that must fail with a message on stderr.
    fn fails(&self, cwd: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let out = self.litze(cwd, args)?;
        if out.status.success() {
            return Err(format!(
                "litze {args:?} unexpectedly succeeded: {}",
                text(&out.stdout)
            )
            .into());
        }
        let stderr = text(&out.stderr);
        if stderr.trim().is_empty() {
            return Err(format!("litze {args:?} failed without a message on stderr").into());
        }
        Ok(stderr)
    }

    fn sess(&self) -> &str {
        self.session.to_str().unwrap_or_default()
    }

    fn agent(&self, name: &str) -> PathBuf {
        self.session.join(name)
    }

    fn start(&self, agents: &[&str]) -> Result<String, Box<dyn Error>> {
        let mut args = vec!["start", self.sess()];
        args.extend_from_slice(agents);
        self.ok(&self.repo, &args)
    }

    fn try_review(&self, review: &str, agents: &[&str]) -> Result<String, Box<dyn Error>> {
        let mut args = vec!["try", self.sess(), review];
        args.extend_from_slice(agents);
        self.ok(&self.repo, &args)
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn write(root: &Path, rel: &str, content: &str) -> TestResult {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(())
}

fn read(root: &Path, rel: &str) -> Result<String, Box<dyn Error>> {
    Ok(fs::read_to_string(root.join(rel))?)
}

#[cfg(unix)]
fn make_executable(path: &Path) -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> TestResult {
    Ok(())
}

#[cfg(unix)]
fn is_executable(path: &Path) -> Result<bool, Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt;
    Ok(fs::metadata(path)?.permissions().mode() & 0o111 != 0)
}

/// Two agents with disjoint edits: one modifies and adds, the other modifies
/// and deletes.
fn disjoint_edits(f: &Fixture) -> TestResult {
    f.start(&["a1", "a2"])?;
    write(&f.agent("a1"), "a.txt", "one\nTWO\nthree\n")?;
    write(&f.agent("a1"), "new.txt", "brand new\n")?;
    write(&f.agent("a2"), "b.txt", "alpha\nBETA\n")?;
    fs::remove_file(f.agent("a2").join("c.txt"))?;
    Ok(())
}

#[test]
fn story_start_status_try_diff_apply() -> TestResult {
    let f = Fixture::new()?;
    // Dirty and untracked content in the original must not reach the copies.
    write(&f.repo, "a.txt", "dirty\n")?;
    write(&f.repo, "secret.txt", "untracked secret\n")?;

    f.start(&["a1", "a2"])?;
    for agent in ["a1", "a2"] {
        let dir = f.agent(agent);
        assert_eq!(
            read(&dir, "a.txt")?,
            "one\ntwo\nthree\n",
            "{agent} copies HEAD bytes"
        );
        assert_eq!(read(&dir, "dir/d.txt")?, "nested\n");
        assert!(
            !dir.join("secret.txt").exists(),
            "{agent} must not get untracked files"
        );
        assert!(
            !dir.join(".git").exists(),
            "{agent} copy must not contain .git"
        );
        #[cfg(unix)]
        assert!(
            is_executable(&dir.join("run.sh"))?,
            "{agent} keeps executable bit"
        );
    }
    assert!(!f.session.starts_with(&f.repo));

    // Restore the original so apply sees the committed bytes.
    f.git(&f.repo, &["checkout", "--", "a.txt"])?;
    fs::remove_file(f.repo.join("secret.txt"))?;

    write(&f.agent("a1"), "a.txt", "one\nTWO\nthree\n")?;
    write(&f.agent("a1"), "new.txt", "brand new\n")?;
    write(&f.agent("a2"), "b.txt", "alpha\nBETA\n")?;
    fs::remove_file(f.agent("a2").join("c.txt"))?;

    let status = f.ok(&f.repo, &["status", f.sess()])?;
    for needle in ["a1", "a2", "a.txt", "new.txt", "b.txt", "c.txt"] {
        assert!(
            status.contains(needle),
            "status mentions {needle}:\n{status}"
        );
    }

    let out = f.try_review("r1", &["a1", "a2"])?;
    let review_dir = f.session.join("reviews").join("r1");
    assert!(
        out.contains("a1") && out.contains("a2"),
        "try names agents:\n{out}"
    );
    assert!(
        out.contains(review_dir.to_str().unwrap_or("reviews/r1")),
        "try prints review directory:\n{out}"
    );
    assert_eq!(read(&review_dir, "a.txt")?, "one\nTWO\nthree\n");
    assert_eq!(read(&review_dir, "b.txt")?, "alpha\nBETA\n");
    assert_eq!(read(&review_dir, "new.txt")?, "brand new\n");
    assert!(!review_dir.join("c.txt").exists());

    let status = f.ok(&f.repo, &["status", f.sess()])?;
    assert!(
        status.contains("r1"),
        "status lists frozen review:\n{status}"
    );

    let diff = f.ok(&f.repo, &["diff", f.sess(), "r1"])?;
    for needle in [
        "a/a.txt",
        "b/new.txt",
        "b/b.txt",
        "a/c.txt",
        "+TWO",
        "+BETA",
    ] {
        assert!(diff.contains(needle), "diff contains {needle}:\n{diff}");
    }
    assert!(
        !diff.contains("run.sh"),
        "diff omits unchanged files:\n{diff}"
    );

    // Edits after the freeze must not leak into the applied result.
    write(&f.agent("a1"), "a.txt", "later edit\n")?;
    let status = f.ok(&f.repo, &["status", f.sess()])?;
    assert_eq!(status.matches("(changed since)").count(), 1);
    // An unrelated dirty edit in the original must survive apply.
    write(&f.repo, "dir/d.txt", "user work\n")?;

    let applied = f.ok(&f.repo, &["apply", f.sess(), "r1"])?;
    for needle in ["a.txt", "b.txt", "new.txt", "c.txt"] {
        assert!(
            applied.contains(needle),
            "apply prints {needle}:\n{applied}"
        );
    }
    assert_eq!(read(&f.repo, "a.txt")?, "one\nTWO\nthree\n");
    assert_eq!(read(&f.repo, "b.txt")?, "alpha\nBETA\n");
    assert_eq!(read(&f.repo, "new.txt")?, "brand new\n");
    assert!(!f.repo.join("c.txt").exists());
    assert_eq!(read(&f.repo, "dir/d.txt")?, "user work\n");
    #[cfg(unix)]
    assert!(is_executable(&f.repo.join("run.sh"))?);

    // Nothing staged or committed.
    assert_eq!(f.git(&f.repo, &["diff", "--cached", "--name-only"])?, "");
    assert_eq!(
        f.git(&f.repo, &["rev-list", "--count", "HEAD"])?.trim(),
        "1"
    );
    Ok(())
}

#[test]
fn try_borrows_file_from_other_repo_and_survives_its_removal() -> TestResult {
    let f = Fixture::new()?;
    let other = f.root.join("other");
    fs::create_dir(&other)?;
    f.git(&other, &["init", "-q"])?;
    write(&other, "lib/util.txt", "borrowed\n")?;
    make_executable(&other.join("lib/util.txt"))?;
    f.commit(&other, "other")?;
    let other_head = f.git(&other, &["rev-parse", "HEAD"])?;
    // Uncommitted change in the other repo must not be borrowed.
    write(&other, "lib/util.txt", "uncommitted\n")?;

    f.start(&["a1"])?;
    write(&f.agent("a1"), "a.txt", "changed\n")?;
    let other_str = other.to_str().unwrap_or_default();
    let out = f.ok(
        &f.repo,
        &[
            "try",
            f.sess(),
            "r1",
            "a1",
            "--from",
            other_str,
            "lib/util.txt",
            "vendor/util.txt",
        ],
    )?;
    assert!(
        out.contains(other_head.trim()),
        "try prints provenance commit:\n{out}"
    );
    assert!(
        out.contains("lib/util.txt"),
        "try prints provenance path:\n{out}"
    );

    fs::remove_dir_all(&other)?;
    fs::remove_dir_all(f.agent("a1"))?;

    let diff = f.ok(&f.repo, &["diff", f.sess(), "r1"])?;
    assert!(diff.contains("vendor/util.txt"), "{diff}");
    f.ok(&f.repo, &["apply", f.sess(), "r1"])?;
    assert_eq!(read(&f.repo, "vendor/util.txt")?, "borrowed\n");
    #[cfg(unix)]
    assert!(is_executable(&f.repo.join("vendor/util.txt"))?);
    assert_eq!(read(&f.repo, "a.txt")?, "changed\n");
    Ok(())
}

#[test]
fn try_refuses_borrow_onto_existing_path() -> TestResult {
    let f = Fixture::new()?;
    let other = f.root.join("other");
    fs::create_dir(&other)?;
    f.git(&other, &["init", "-q"])?;
    write(&other, "x.txt", "x\n")?;
    f.commit(&other, "other")?;
    f.start(&["a1"])?;
    let other_str = other.to_str().unwrap_or_default();
    f.fails(
        &f.repo,
        &[
            "try",
            f.sess(),
            "r1",
            "a1",
            "--from",
            other_str,
            "x.txt",
            "a.txt",
        ],
    )?;
    f.fails(
        &f.repo,
        &[
            "try",
            f.sess(),
            "r2",
            "a1",
            "--from",
            other_str,
            "x.txt",
            "../x.txt",
        ],
    )?;
    f.fails(
        &f.repo,
        &[
            "try",
            f.sess(),
            "r3",
            "a1",
            "--from",
            other_str,
            "missing.txt",
            "y.txt",
        ],
    )?;
    Ok(())
}

#[test]
fn conflicting_agents_are_reported_and_never_autochosen() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["a1", "a2"])?;
    write(&f.agent("a1"), "a.txt", "one\nLEFT\nthree\n")?;
    write(&f.agent("a2"), "a.txt", "one\nRIGHT\nthree\n")?;

    let status = f.ok(&f.repo, &["status", f.sess()])?;
    assert!(status.contains("a1") && status.contains("a2") && status.contains("a.txt"));

    let stderr = f.fails(&f.repo, &["try", f.sess(), "r1", "a1", "a2"])?;
    assert!(
        stderr.contains("a.txt"),
        "conflict names the path:\n{stderr}"
    );
    assert_eq!(read(&f.repo, "a.txt")?, "one\ntwo\nthree\n");
    // The failed review cannot be applied.
    f.fails(&f.repo, &["apply", f.sess(), "r1"])?;

    // Each side alone still composes.
    let out = f.try_review("left", &["a1"])?;
    assert!(out.contains("a1"));
    f.ok(&f.repo, &["apply", f.sess(), "left"])?;
    assert_eq!(read(&f.repo, "a.txt")?, "one\nLEFT\nthree\n");
    Ok(())
}

#[test]
fn start_rejects_bad_input() -> TestResult {
    let f = Fixture::new()?;
    // Missing agents, unsafe or reserved names, duplicates.
    f.fails(&f.repo, &["start", f.sess()])?;
    f.fails(&f.repo, &["start", f.sess(), "../evil"])?;
    f.fails(&f.repo, &["start", f.sess(), "-dash"])?;
    f.fails(&f.repo, &["start", f.sess(), "reviews"])?;
    f.fails(&f.repo, &["start", f.sess(), "a1", "a1"])?;
    // Not from the repository root.
    f.fails(&f.repo.join("dir"), &["start", f.sess(), "a1"])?;
    assert!(!f.session.exists(), "failed starts leave no session");

    // Existing session is never replaced, and its contents survive.
    f.start(&["a1"])?;
    write(&f.agent("a1"), "a.txt", "keep\n")?;
    f.fails(&f.repo, &["start", f.sess(), "a2"])?;
    assert_eq!(read(&f.agent("a1"), "a.txt")?, "keep\n");

    // A pre-existing foreign directory is not taken over.
    let foreign = f.root.join("foreign");
    write(&foreign, "mine.txt", "mine\n")?;
    f.fails(
        &f.repo,
        &["start", foreign.to_str().unwrap_or_default(), "a1"],
    )?;
    assert_eq!(read(&foreign, "mine.txt")?, "mine\n");
    Ok(())
}

#[test]
fn try_rejects_bad_selection_and_reused_names() -> TestResult {
    let f = Fixture::new()?;
    disjoint_edits(&f)?;
    f.fails(&f.repo, &["try", f.sess(), "r1"])?;
    f.fails(&f.repo, &["try", f.sess(), "r1", "ghost"])?;
    f.fails(&f.repo, &["try", f.sess(), "../r1", "a1"])?;
    f.try_review("r1", &["a1"])?;
    write(
        &f.session.join("reviews").join("r1"),
        "a.txt",
        "test tweak\n",
    )?;
    // Review names are reserved even across different selections.
    f.fails(&f.repo, &["try", f.sess(), "r1", "a2"])?;
    assert_eq!(
        read(&f.session.join("reviews").join("r1"), "a.txt")?,
        "test tweak\n"
    );
    f.fails(&f.repo, &["diff", f.sess(), "nope"])?;
    Ok(())
}

#[test]
fn apply_refuses_changed_original_without_partial_writes() -> TestResult {
    let f = Fixture::new()?;
    disjoint_edits(&f)?;
    f.try_review("r1", &["a1", "a2"])?;

    // The user edited a file the review also changes.
    write(&f.repo, "a.txt", "user edit\n")?;
    let stderr = f.fails(&f.repo, &["apply", f.sess(), "r1"])?;
    assert!(stderr.contains("a.txt"), "{stderr}");
    assert_eq!(read(&f.repo, "a.txt")?, "user edit\n");
    assert_eq!(read(&f.repo, "b.txt")?, "alpha\nbeta\n");
    assert!(f.repo.join("c.txt").exists());
    assert!(!f.repo.join("new.txt").exists());
    Ok(())
}

#[test]
fn apply_refuses_existing_file_at_added_path() -> TestResult {
    let f = Fixture::new()?;
    disjoint_edits(&f)?;
    f.try_review("r1", &["a1"])?;
    write(&f.repo, "new.txt", "untracked user file\n")?;
    f.fails(&f.repo, &["apply", f.sess(), "r1"])?;
    assert_eq!(read(&f.repo, "new.txt")?, "untracked user file\n");
    assert_eq!(read(&f.repo, "a.txt")?, "one\ntwo\nthree\n");
    Ok(())
}

#[test]
fn apply_refuses_staged_change_to_affected_path() -> TestResult {
    let f = Fixture::new()?;
    disjoint_edits(&f)?;
    f.try_review("r1", &["a2"])?;
    write(&f.repo, "b.txt", "staged\n")?;
    f.git(&f.repo, &["add", "b.txt"])?;
    write(&f.repo, "b.txt", "alpha\nbeta\n")?;
    f.fails(&f.repo, &["apply", f.sess(), "r1"])?;
    assert_eq!(
        f.git(&f.repo, &["diff", "--cached", "--name-only"])?.trim(),
        "b.txt"
    );
    assert!(f.repo.join("c.txt").exists());
    Ok(())
}

#[test]
fn apply_refuses_moved_head_and_wrong_directory() -> TestResult {
    let f = Fixture::new()?;
    disjoint_edits(&f)?;
    f.try_review("r1", &["a2"])?;
    f.fails(&f.repo.join("dir"), &["apply", f.sess(), "r1"])?;
    write(&f.repo, "unrelated.txt", "x\n")?;
    f.commit(&f.repo, "move head")?;
    f.fails(&f.repo, &["apply", f.sess(), "r1"])?;
    assert_eq!(read(&f.repo, "b.txt")?, "alpha\nbeta\n");
    Ok(())
}

#[test]
fn apply_refuses_tracked_edit_in_review_but_allows_generated_files() -> TestResult {
    let f = Fixture::new()?;
    disjoint_edits(&f)?;
    f.try_review("clean", &["a1"])?;
    f.try_review("touched", &["a2"])?;

    // Generated test output in an ignored directory is fine.
    write(
        &f.session.join("reviews").join("clean"),
        "target/out.log",
        "built\n",
    )?;
    f.ok(&f.repo, &["apply", f.sess(), "clean"])?;
    assert_eq!(read(&f.repo, "a.txt")?, "one\nTWO\nthree\n");
    assert!(
        !f.repo.join("target").exists(),
        "generated files are not applied"
    );

    // A hand edit to a reviewed source means the review is no longer the frozen candidate.
    write(
        &f.session.join("reviews").join("touched"),
        "b.txt",
        "hand edit\n",
    )?;
    f.fails(&f.repo, &["apply", f.sess(), "touched"])?;
    assert_eq!(read(&f.repo, "b.txt")?, "alpha\nbeta\n");
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlinks_in_agent_workspace_are_rejected() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["a1"])?;
    write(&f.root, "outside.txt", "secret\n")?;
    std::os::unix::fs::symlink(f.root.join("outside.txt"), f.agent("a1").join("link.txt"))?;
    f.fails(&f.repo, &["try", f.sess(), "r1", "a1"])?;
    assert!(!f.repo.join("link.txt").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn executable_bit_change_is_carried_or_refused_never_lost() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["a1"])?;
    write(&f.agent("a1"), "b.txt", "#!/bin/sh\n")?;
    make_executable(&f.agent("a1").join("b.txt"))?;
    let out = f.litze(&f.repo, &["try", f.sess(), "r1", "a1"])?;
    if out.status.success() {
        f.ok(&f.repo, &["apply", f.sess(), "r1"])?;
        assert_eq!(read(&f.repo, "b.txt")?, "#!/bin/sh\n");
        assert!(is_executable(&f.repo.join("b.txt"))?);
    } else {
        assert_ne!(text(&out.stderr).trim(), "");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn try_refuses_a_replaced_agent_directory() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api"])?;
    fs::rename(f.agent("api"), f.root.join("elsewhere"))?;
    std::os::unix::fs::symlink(f.root.join("elsewhere"), f.agent("api"))?;
    f.fails(&f.repo, &["try", f.sess(), "first", "api"])?;
    assert!(!f.session.join("reviews/first").exists());
    Ok(())
}

#[test]
fn apply_checks_deletions_in_the_review_copy() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api"])?;
    fs::remove_file(f.agent("api").join("c.txt"))?;
    f.try_review("first", &["api"])?;
    write(&f.session.join("reviews/first"), "c.txt", "restored")?;
    f.fails(&f.repo, &["apply", f.sess(), "first"])?;
    assert_eq!(read(&f.repo, "c.txt")?, "remove me\n");
    fs::remove_dir_all(f.session.join("reviews/first"))?;
    f.ok(&f.repo, &["apply", f.sess(), "first"])?;
    assert!(!f.repo.join("c.txt").exists());
    Ok(())
}

#[test]
fn shared_base_blob_is_verified_before_diff_and_apply() -> TestResult {
    let f = Fixture::new()?;
    write(&f.repo, "alias", "alpha\nbeta\n")?;
    f.commit(&f.repo, "duplicate")?;
    f.start(&["api"])?;
    let blobs = f.session.join(".litze/blobs");
    assert_eq!(fs::read_dir(&blobs)?.count(), 6);
    write(&f.agent("api"), "a.txt", "edit")?;
    f.try_review("first", &["api"])?;
    let shared = litze::BlobId::of(b"alpha\nbeta\n");
    fs::write(blobs.join(shared.to_string()), "damaged")?;
    f.fails(&f.repo, &["diff", f.sess(), "first"])?;
    f.fails(&f.repo, &["apply", f.sess(), "first"])?;
    assert_eq!(read(&f.repo, "a.txt")?, "one\ntwo\nthree\n");
    Ok(())
}

#[test]
fn staged_parents_and_children_block_the_whole_patch() -> TestResult {
    for (staged, added) in [("new", "new/child"), ("new/child", "new")] {
        let f = Fixture::new()?;
        f.start(&["api"])?;
        write(&f.agent("api"), added, "agent")?;
        write(&f.agent("api"), "a.txt", "also edited")?;
        f.try_review("first", &["api"])?;
        write(&f.repo, staged, "staged")?;
        f.git(&f.repo, &["add", staged])?;
        fs::remove_file(f.repo.join(staged))?;
        if staged.contains('/') {
            fs::remove_dir(f.repo.join("new"))?;
        }
        let index = f.git(&f.repo, &["ls-files", "--stage"])?;
        let error = f.fails(&f.repo, &["apply", f.sess(), "first"])?;
        assert!(
            error.contains("staged") && error.contains(staged),
            "{error}"
        );
        assert_eq!(f.git(&f.repo, &["ls-files", "--stage"])?, index);
        assert_eq!(read(&f.repo, "a.txt")?, "one\ntwo\nthree\n");
        assert!(!f.repo.join("new").exists());
    }
    Ok(())
}

#[test]
fn unsupported_changes_of_shape_fail_before_reserving_a_review() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api"])?;
    let dir = f.agent("api");
    fs::remove_file(dir.join("a.txt"))?;
    fs::create_dir(dir.join("a.txt"))?;
    f.fails(&f.repo, &["try", f.sess(), "first", "api"])?;
    write(&dir, "a.txt/child", "new")?;
    f.fails(&f.repo, &["try", f.sess(), "first", "api"])?;
    fs::remove_dir_all(dir.join("a.txt"))?;
    write(&dir, "A.txt", "case-only rename")?;
    f.fails(&f.repo, &["try", f.sess(), "first", "api"])?;
    fs::remove_file(dir.join("A.txt"))?;
    fs::remove_dir_all(dir.join("dir"))?;
    write(&dir, "dir", "replaced")?;
    f.fails(&f.repo, &["try", f.sess(), "first", "api"])?;
    fs::remove_file(dir.join("dir"))?;
    f.try_review("first", &["api"])?;
    Ok(())
}

#[test]
fn binary_changes_and_ignored_tracked_files_round_trip() -> TestResult {
    let f = Fixture::new()?;
    fs::write(f.repo.join("binary"), [0, 255, 1])?;
    write(&f.repo, "target/tracked", "tracked")?;
    f.git(&f.repo, &["add", "-f", "target/tracked"])?;
    f.commit(&f.repo, "binary and tracked")?;
    f.start(&["api"])?;
    let dir = f.agent("api");
    fs::write(dir.join("binary"), [0, 253, 2])?;
    write(&dir, "target/tracked", "updated")?;
    write(&dir, "target/artifact", "temporary")?;
    let status = f.ok(&f.session, &["status", "."])?;
    assert!(status.contains("binary") && status.contains("target/tracked"));
    assert!(!status.contains("target/artifact"));
    f.try_review("first", &["api"])?;
    let patch = f.ok(&f.session, &["diff", ".", "first"])?;
    assert!(patch.contains("GIT binary patch"));
    f.ok(&f.repo, &["apply", f.sess(), "first"])?;
    assert_eq!(fs::read(f.repo.join("binary"))?, [0, 253, 2]);
    assert_eq!(read(&f.repo, "target/tracked")?, "updated");
    assert!(!f.repo.join("target/artifact").exists());
    Ok(())
}

#[test]
fn explain_line_ending_mismatch() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api"])?;
    write(&f.agent("api"), "a.txt", "new")?;
    f.try_review("first", &["api"])?;
    f.git(&f.repo, &["config", "core.autocrlf", "true"])?;
    write(&f.repo, "a.txt", "one\r\ntwo\r\nthree\r\n")?;
    let error = f.fails(&f.repo, &["apply", f.sess(), "first"])?;
    assert!(error.contains("core.autocrlf"), "{error}");
    assert_eq!(read(&f.repo, "a.txt")?, "one\r\ntwo\r\nthree\r\n");
    Ok(())
}

#[test]
#[cfg(unix)]
fn new_executable_modes_are_part_of_the_review() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api"])?;
    let dir = f.agent("api");
    write(&dir, "tool", "#!/bin/sh\n")?;
    write(&dir, "run.sh", "#!/bin/sh\necho changed\n")?;
    f.try_review("plain", &["api"])?;
    make_executable(&dir.join("tool"))?;
    let status = f.ok(&f.repo, &["status", f.sess()])?;
    assert!(status.contains("(changed since)"), "{status}");
    f.try_review("executable", &["api"])?;
    for (name, mode) in [("plain", "100644"), ("executable", "100755")] {
        let patch = f.ok(&f.repo, &["diff", f.sess(), name])?;
        assert!(patch.contains(&format!("new file mode {mode}")), "{patch}");
    }
    f.ok(&f.repo, &["apply", f.sess(), "executable"])?;
    assert!(is_executable(&f.repo.join("tool"))?);
    assert!(is_executable(&f.repo.join("run.sh"))?);
    Ok(())
}

#[test]
fn edits_to_the_recorded_source_of_a_borrowed_file_are_refused() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api"])?;
    f.ok(
        &f.repo,
        &[
            "try",
            f.sess(),
            "first",
            "api",
            "--from",
            ".",
            "a.txt",
            "copy",
        ],
    )?;
    let status: serde_json::Value =
        serde_json::from_str(&f.ok(&f.repo, &["status", "--json", f.sess()])?)?;
    let borrowed = status
        .pointer("/reviews/0/sources/0")
        .ok_or("lost source")?;
    assert_eq!(borrowed.get("source"), Some(&serde_json::json!("a.txt")));
    assert_eq!(borrowed.get("dest"), Some(&serde_json::json!("copy")));
    assert_eq!(borrowed.get("commit"), status.get("commit"));
    let record = f.session.join(".litze/reviews/first/review.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&record)?)?;
    let source = json
        .pointer_mut("/borrowed/0/source")
        .ok_or("missing source")?;
    *source = serde_json::json!("b.txt");
    fs::write(&record, serde_json::to_vec(&json)?)?;
    f.fails(&f.repo, &["diff", f.sess(), "first"])?;
    f.fails(&f.repo, &["apply", f.sess(), "first"])?;
    assert!(!f.repo.join("copy").exists());
    Ok(())
}

#[test]
fn status_shows_frozen_and_newer_drafts_and_guards_apply() -> TestResult {
    use serde_json::{Value, json};
    let f = Fixture::new()?;
    f.start(&["api", "ui"])?;
    write(&f.agent("api"), "a.txt", "first")?;
    f.try_review("first", &["api"])?;
    write(&f.agent("api"), "a.txt", "newer")?;
    write(&f.agent("ui"), "a.txt", "panel")?;
    let status: Value = serde_json::from_str(&f.ok(&f.repo, &["status", "--json", f.sess()])?)?;
    assert_eq!(status.get("version"), Some(&json!(1)));
    assert_eq!(status.get("pending"), Some(&json!(false)));
    assert_eq!(status.get("head"), status.get("commit"));
    assert_eq!(
        status.get("overlaps"),
        Some(&json!([{"path":"a.txt","agents":["api","ui"]}]))
    );
    let saved = status.pointer("/reviews/0").ok_or("missing review")?;
    assert_eq!(saved.get("changed_since"), Some(&json!(["api"])));
    assert_ne!(
        saved.pointer("/revisions/api").ok_or("missing revision")?,
        status
            .pointer("/agents/0/revision")
            .ok_or("missing agent")?
    );
    assert_eq!(
        saved.get("changes"),
        Some(&json!([{"path":"a.txt","kind":"modified"}]))
    );
    let expected = saved
        .get("identity")
        .and_then(Value::as_str)
        .ok_or("missing review identity")?;
    assert_eq!(expected.len(), 64);
    f.fails(
        &f.repo,
        &["apply", f.sess(), "first", "--identity", &"0".repeat(64)],
    )?;
    assert_eq!(read(&f.repo, "a.txt")?, "one\ntwo\nthree\n");
    f.ok(
        &f.repo,
        &["apply", f.sess(), "first", "--identity", expected],
    )?;
    assert_eq!(read(&f.repo, "a.txt")?, "first");
    Ok(())
}

#[test]
fn partial_status_is_readable_but_fails_and_stale_clients_cannot_freeze() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api", "ui"])?;
    let result = Command::new(env!("CARGO_BIN_EXE_litze"))
        .current_dir(&f.repo)
        .env("LITZE_SESSION_ID", "old")
        .args(["try", f.sess(), "first", "api"])
        .output()?;
    assert!(!result.status.success());
    assert!(!f.session.join("reviews/first").exists());
    fs::remove_dir_all(f.agent("ui"))?;
    let out = f.litze(&f.repo, &["status", "--json", f.sess()])?;
    assert_eq!(out.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    assert!(
        report
            .pointer("/agents/0/revision")
            .is_some_and(serde_json::Value::is_string)
    );
    assert!(
        report
            .pointer("/agents/1/error")
            .is_some_and(serde_json::Value::is_string)
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn busy_session_or_checkout_stops_writes_before_they_begin() -> TestResult {
    use nix::fcntl::{Flock, FlockArg};
    let f = Fixture::new()?;
    f.start(&["api"])?;
    write(&f.agent("api"), "a.txt", "edit")?;
    let guard = Flock::lock(fs::File::open(&f.session)?, FlockArg::LockSharedNonblock)
        .map_err(|(_, err)| err)?;
    f.ok(&f.repo, &["status", f.sess()])?;
    f.fails(&f.repo, &["try", f.sess(), "first", "api"])?;
    drop(guard);
    f.try_review("first", &["api"])?;
    let _guard = Flock::lock(fs::File::open(&f.repo)?, FlockArg::LockExclusiveNonblock)
        .map_err(|(_, err)| err)?;
    f.fails(&f.repo, &["apply", f.sess(), "first"])?;
    assert_eq!(read(&f.repo, "a.txt")?, "one\ntwo\nthree\n");
    Ok(())
}

#[test]
fn inspect_live_and_frozen_edits_on_one_line() -> TestResult {
    let f = Fixture::new()?;
    let old = "fn run() {\r\n\t👩🏾‍💻 search(query, 10, 4);\r\n}\r\n";
    let new = old.replace("10, 4", "20, 6");
    write(&f.repo, "search.rs", old)?;
    f.commit(&f.repo, "search")?;
    f.start(&["api", "ui"])?;
    write(&f.agent("api"), "search.rs", &new)?;
    write(&f.agent("ui"), "search.rs", &old.replace("query", "term"))?;
    let live = f.ok(&f.repo, &["diff", f.sess(), "--agent", "api", "--edits"])?;
    assert_eq!(
        live,
        "modified search.rs\n  2:18 → 2:18  \"1\" → \"2\"\n  2:22 → 2:22  \"4\" → \"6\"\n"
    );
    let draft: serde_json::Value =
        serde_json::from_str(&f.ok(&f.repo, &["diff", f.sess(), "--agent", "api", "--json"])?)?;
    assert_eq!(
        draft
            .pointer("/source/agent")
            .and_then(serde_json::Value::as_str),
        Some("api")
    );
    let patch = f.ok(&f.repo, &["diff", f.sess(), "--agent", "api"])?;
    assert!(patch.contains("diff --git a/search.rs b/search.rs"));
    let report = f.try_review("together", &["ui", "api"])?;
    assert!(report.contains("combined text edits in search.rs"));
    assert_eq!(
        read(&f.session, "reviews/together/search.rs")?,
        new.replace("query", "term")
    );
    write(&f.agent("ui"), "search.rs", &old.replace("10", "30"))?;
    let err = f.fails(&f.repo, &["try", f.sess(), "both", "api", "ui"])?;
    assert!(err.contains("edit/edit on search.rs") && err.contains("--edits"));
    assert!(!f.session.join("reviews/both").exists());
    f.try_review("first", &["api"])?;
    write(&f.agent("api"), "search.rs", "next draft\n")?;
    assert_eq!(f.ok(&f.repo, &["diff", f.sess(), "first"])?, patch);
    assert_eq!(
        f.ok(&f.repo, &["diff", f.sess(), "first", "--edits"])?,
        live
    );
    let saved: serde_json::Value =
        serde_json::from_str(&f.ok(&f.repo, &["diff", f.sess(), "first", "--json"])?)?;
    assert_eq!(draft.get("files"), saved.get("files"));
    let identity = saved
        .pointer("/source/identity")
        .and_then(serde_json::Value::as_str)
        .ok_or("no identity")?;
    assert_eq!(
        f.ok(
            &f.repo,
            &["diff", f.sess(), "first", "--identity", identity, "--edits"]
        )?,
        live
    );
    let changes = saved
        .pointer("/files/0/edits")
        .and_then(serde_json::Value::as_array)
        .ok_or("no edits")?;
    assert_eq!(changes.len(), 2);
    let mut rebuilt = old.to_string();
    for change in changes.iter().rev() {
        let span = |side: &str| -> Result<std::ops::Range<usize>, Box<dyn Error>> {
            let at = |key| {
                change
                    .pointer(&format!("/{side}/{key}"))
                    .and_then(serde_json::Value::as_u64)
                    .ok_or("no offset")
            };
            Ok(usize::try_from(at("start")?)?..usize::try_from(at("end")?)?)
        };
        let range = span("old")?;
        assert_eq!(
            old.get(range.clone()),
            change
                .pointer("/old/text")
                .and_then(serde_json::Value::as_str)
        );
        let replacement = new.get(span("new")?).ok_or("wrong new range")?;
        assert_eq!(
            Some(replacement),
            change
                .pointer("/new/text")
                .and_then(serde_json::Value::as_str)
        );
        rebuilt.replace_range(range, replacement);
    }
    assert_eq!(rebuilt, new);
    assert_eq!(read(&f.repo, "search.rs")?, old);
    assert_eq!(read(&f.agent("api"), "search.rs")?, "next draft\n");
    Ok(())
}

#[test]
fn inspect_empty_binary_and_invisible_edits() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api"])?;
    let dir = f.agent("api");
    fs::write(dir.join("a.txt"), "one\ntwo\nthree")?;
    fs::remove_file(dir.join("b.txt"))?;
    fs::write(dir.join("empty"), "")?;
    fs::write(dir.join("nul"), b"secret\0text")?;
    fs::write(dir.join("invalid"), [0xff])?;
    fs::write(dir.join("long"), "x".repeat(900))?;
    f.try_review("first", &["api"])?;
    let summary = f.ok(&f.repo, &["diff", f.sess(), "first", "--edits"])?;
    assert!(summary.contains("3:6 → 3:6  \"\\n\" → \"\""));
    assert!(summary.contains("binary  0 → 11 bytes"));
    assert!(summary.contains("empty file"));
    assert!(summary.contains("… (900 bytes)"));
    let raw = f.ok(&f.repo, &["diff", f.sess(), "first", "--json"])?;
    assert!(!raw.contains("secret"));
    let json: serde_json::Value = serde_json::from_str(&raw)?;
    let files = json
        .get("files")
        .and_then(serde_json::Value::as_array)
        .ok_or("no files")?;
    let file = |path| {
        files
            .iter()
            .find(|f| f.get("path").and_then(serde_json::Value::as_str) == Some(path))
            .ok_or("missing path")
    };
    for path in ["nul", "invalid"] {
        assert_eq!(file(path)?.get("binary"), Some(&serde_json::json!(true)));
        assert_eq!(file(path)?.get("edits"), Some(&serde_json::json!([])));
    }
    assert_eq!(
        file("empty")?.get("kind"),
        Some(&serde_json::json!("added"))
    );
    assert_eq!(
        file("b.txt")?.pointer("/edits/0/old/text"),
        Some(&serde_json::json!("alpha\nbeta\n"))
    );
    assert_eq!(
        file("long")?.pointer("/edits/0/new/text"),
        Some(&serde_json::json!("x".repeat(900)))
    );
    Ok(())
}

#[test]
fn diff_rejects_bad_requests_before_printing_edits() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api"])?;
    write(&f.agent("api"), "a.txt", "changed\n")?;
    f.try_review("first", &["api"])?;
    for rest in [
        &["--agent", "../repo", "--json"][..],
        &["--agent", "api", "--identity", "bad"],
        &["--agent"],
        &["first", "--json", "--json"],
        &["first", "--edits", "--json"],
        &["first", "--agent", "api"],
        &["first", "--json", "--identity", "bad"],
        &["first", "--identity", "bad", "--edits"],
        &["first", "--edits", "--other"],
    ] {
        let args = [&["diff", f.sess()][..], rest].concat();
        let out = f.litze(&f.repo, &args)?;
        assert!(!out.status.success() && out.stdout.is_empty(), "{args:?}");
    }
    Ok(())
}

#[test]
fn shared_line_freezes_each_contribution_and_applies_only_the_review() -> TestResult {
    use serde_json::{Value, json};
    let f = Fixture::new()?;
    let base = "view(limit: 0, icon: false, key: 'F')\n";
    let merged = "view(limit: 2, icon: true, key: 'K')\n";
    write(&f.repo, "view", base)?;
    f.commit(&f.repo, "add settings")?;
    f.start(&["api", "ui", "keys"])?;
    let index = f.git(&f.repo, &["ls-files", "--stage"])?;
    for (agent, old, new) in [
        ("api", "0", "2"),
        ("ui", "false", "true"),
        ("keys", "F", "K"),
    ] {
        write(&f.agent(agent), "view", &base.replace(old, new))?;
        write(&f.agent(agent), "a.txt", "same change\n")?;
    }
    f.try_review("first", &["api", "ui", "keys"])?;
    f.try_review("second", &["keys", "ui", "api"])?;
    write(&f.agent("api"), "view", "later\n")?;
    let status: Value = serde_json::from_str(&f.ok(&f.repo, &["status", "--json", f.sess()])?)?;
    assert_eq!(
        status.pointer("/reviews/0/combined"),
        Some(&json!(["view"]))
    );
    assert_eq!(
        status.pointer("/reviews/0/changed_since"),
        Some(&json!(["api"]))
    );
    assert_eq!(
        status
            .pointer("/reviews/0/candidate")
            .ok_or("no candidate")?,
        status
            .pointer("/reviews/1/candidate")
            .ok_or("no candidate")?
    );
    let id = status
        .pointer("/reviews/0/identity")
        .and_then(Value::as_str)
        .ok_or("no identity")?;
    let diff = f.ok(&f.repo, &["diff", f.sess(), "first", "--identity", id])?;
    assert!(diff.contains(&format!("+{merged}")));
    assert_eq!(read(&f.session, "reviews/first/view")?, merged);
    write(&f.repo, "view", "my edit\n")?;
    f.fails(&f.repo, &["apply", f.sess(), "first"])?;
    assert_eq!(read(&f.repo, "a.txt")?, "one\ntwo\nthree\n");
    write(&f.repo, "view", base)?;
    f.ok(&f.repo, &["apply", f.sess(), "first", "--identity", id])?;
    assert_eq!(read(&f.repo, "view")?, merged);
    assert_eq!(read(&f.agent("api"), "view")?, "later\n");
    assert_eq!(f.git(&f.repo, &["ls-files", "--stage"])?, index);
    Ok(())
}

#[test]
fn incompatible_edits_do_not_claim_review_names_or_alter_inputs() -> TestResult {
    let f = Fixture::new()?;
    fs::write(f.repo.join("data"), b"one\0two")?;
    write(&f.repo, "timeout", "timeout = 1000\n")?;
    f.commit(&f.repo, "binary and numeric inputs")?;
    f.start(&["left", "right"])?;
    for (path, a, b) in [
        ("data", "ONE\0two", "one\0TWO"),
        ("timeout", "timeout = 2000\n", "timeout = 1005\n"),
        ("new", "one", "two"),
        ("a.txt", "Xone\ntwo\nthree\n", "Yone\ntwo\nthree\n"),
    ] {
        write(&f.agent("left"), path, a)?;
        write(&f.agent("right"), path, b)?;
        let error = f.fails(&f.repo, &["try", f.sess(), "first", "left", "right"])?;
        assert!(error.contains(path));
        assert_eq!(read(&f.agent("left"), path)?, a);
        assert_eq!(read(&f.agent("right"), path)?, b);
        assert!(!f.session.join("reviews/first").exists());
        assert!(!f.session.join(".litze/reviews/first").exists());
        write(&f.agent("right"), path, a)?;
    }
    f.try_review("first", &["left", "right"])?;
    assert_eq!(read(&f.repo, "data")?, "one\0two");
    Ok(())
}

#[test]
fn combined_reviews_use_format_3_and_refuse_a_damaged_merged_result() -> TestResult {
    use serde_json::Value;
    let f = Fixture::new()?;
    f.start(&["api", "ui"])?;
    write(&f.agent("api"), "a.txt", "ONE\ntwo\nthree\n")?;
    write(&f.agent("ui"), "a.txt", "one\ntwo\nTHREE\n")?;
    write(&f.agent("ui"), "b.txt", "alpha\nBETA\n")?;
    f.try_review("text", &["api", "ui"])?;
    f.try_review("plain", &["ui"])?;
    let format = |review: &str| -> Result<Value, Box<dyn Error>> {
        let path = f
            .session
            .join(format!(".litze/reviews/{review}/review.json"));
        let record: Value = serde_json::from_str(&fs::read_to_string(path)?)?;
        Ok(record.get("format").cloned().unwrap_or(Value::Null))
    };
    assert_eq!(format("text")?, 3);
    assert_eq!(format("plain")?, 2);
    let session: Value =
        serde_json::from_str(&fs::read_to_string(f.session.join(".litze/session.json"))?)?;
    assert_eq!(session.get("format"), Some(&Value::from(2)));
    let merged = "ONE\ntwo\nTHREE\n";
    assert!(f.ok(&f.repo, &["diff", f.sess(), "text"])?.contains("+ONE"));

    let blob = f
        .session
        .join(".litze/blobs")
        .join(litze::BlobId::of(merged.as_bytes()).to_string());
    let saved = fs::read(&blob)?;
    fs::write(&blob, "damaged")?;
    f.fails(&f.repo, &["diff", f.sess(), "text"])?;
    f.fails(&f.repo, &["apply", f.sess(), "text"])?;
    f.fails(&f.repo, &["recover", f.sess(), "text"])?;
    assert_eq!(read(&f.repo, "a.txt")?, "one\ntwo\nthree\n");
    f.ok(&f.repo, &["diff", f.sess(), "plain"])?;

    fs::write(&blob, saved)?;
    f.ok(&f.repo, &["apply", f.sess(), "text"])?;
    assert_eq!(read(&f.repo, "a.txt")?, merged);
    assert_eq!(read(&f.repo, "b.txt")?, "alpha\nBETA\n");
    Ok(())
}

/// The layout of a project set up for coding agents: one linked file and one
/// linked directory.
#[cfg(unix)]
fn link_agent_files(f: &Fixture) -> TestResult {
    use std::os::unix::fs::symlink;
    write(&f.repo, "AGENTS.md", "Use stable Rust.\n")?;
    write(&f.repo, ".agents/skills/check/SKILL.md", "Run the tests.\n")?;
    fs::create_dir_all(f.repo.join(".claude/skills"))?;
    symlink("AGENTS.md", f.repo.join("CLAUDE.md"))?;
    symlink(
        "../../.agents/skills/check",
        f.repo.join(".claude/skills/check"),
    )?;
    f.commit(&f.repo, "agent files")
}

#[cfg(unix)]
#[test]
fn tracked_symlinks_survive_a_whole_session() -> TestResult {
    let f = Fixture::new()?;
    link_agent_files(&f)?;
    f.start(&["a1", "a2"])?;
    let skill = Path::new("../../.agents/skills/check");
    let has_links = |root: &Path| -> Result<bool, Box<dyn Error>> {
        Ok(
            fs::read_link(root.join("CLAUDE.md"))? == Path::new("AGENTS.md")
                && fs::read_link(root.join(".claude/skills/check"))? == skill,
        )
    };
    assert!(has_links(&f.agent("a1"))?);
    let status = f.ok(&f.repo, &["status", f.sess()])?;
    assert!(status.contains("agent a1: 0 changed path(s)"), "{status}");

    // Edits through a link reach the copy's own file, never the checkout.
    write(&f.agent("a1"), "CLAUDE.md", "Use stable Rust 2024.\n")?;
    write(
        &f.agent("a2"),
        ".claude/skills/check/extra.md",
        "More tests.\n",
    )?;
    assert_eq!(read(&f.repo, "AGENTS.md")?, "Use stable Rust.\n");
    let status = f.ok(&f.repo, &["status", f.sess()])?;
    assert!(status.contains("  modified AGENTS.md\n"), "{status}");
    assert!(
        status.contains("  added .agents/skills/check/extra.md\n"),
        "{status}"
    );
    assert!(!status.contains("CLAUDE.md"), "{status}");

    f.try_review("first", &["a1", "a2"])?;
    assert!(has_links(&f.session.join("reviews/first"))?);
    let patch = f.ok(&f.repo, &["diff", f.sess(), "first"])?;
    assert!(patch.contains("+Use stable Rust 2024."), "{patch}");
    f.ok(&f.repo, &["apply", f.sess(), "first"])?;
    assert!(has_links(&f.repo)?);
    assert_eq!(read(&f.repo, "CLAUDE.md")?, "Use stable Rust 2024.\n");
    let changed = f.git(&f.repo, &["status", "--porcelain", "-uall"])?;
    assert_eq!(changed, " M AGENTS.md\n?? .agents/skills/check/extra.md\n");
    Ok(())
}

#[cfg(unix)]
#[test]
fn changed_symlinks_are_reported_never_dropped() -> TestResult {
    use std::os::unix::fs::symlink;
    let f = Fixture::new()?;
    link_agent_files(&f)?;
    f.start(&["a1", "a2"])?;

    // Many editors save by renaming a new file over the path.
    let link = f.agent("a1").join("CLAUDE.md");
    fs::remove_file(&link)?;
    write(&f.agent("a1"), "CLAUDE.md", "replaced\n")?;
    write(&f.agent("a2"), "a.txt", "edit\n")?;
    let error = f.fails(&f.repo, &["try", f.sess(), "first", "a1"])?;
    assert!(error.contains("CLAUDE.md -> AGENTS.md"), "{error}");
    let status = f.litze(&f.repo, &["status", f.sess()])?;
    assert!(!status.status.success());
    assert!(text(&status.stdout).contains("agent a2: 1 changed path(s)"));

    // Retargeting and deleting are refused too, also when a rule ignores it.
    fs::remove_file(&link)?;
    symlink("a.txt", &link)?;
    f.fails(&f.repo, &["try", f.sess(), "first", "a1"])?;
    fs::remove_file(&link)?;
    write(&f.agent("a1"), ".gitignore", "target/\nCLAUDE.md\n")?;
    f.fails(&f.repo, &["diff", f.sess(), "--agent", "a1"])?;
    symlink("AGENTS.md", &link)?;
    f.try_review("first", &["a1", "a2"])?;

    // A link edited in the review copy would be lost by apply.
    let copy = f.session.join("reviews/first/CLAUDE.md");
    fs::remove_file(&copy)?;
    fs::write(&copy, "hand edit")?;
    let error = f.fails(&f.repo, &["apply", f.sess(), "first"])?;
    assert!(error.contains("CLAUDE.md"), "{error}");
    assert_eq!(read(&f.repo, "a.txt")?, "one\ntwo\nthree\n");
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlinks_out_of_the_project_and_files_below_links_are_refused() -> TestResult {
    let f = Fixture::new()?;
    link_agent_files(&f)?;
    f.start(&["a1"])?;
    write(&f.agent("a1"), "a.txt", "edit\n")?;
    let other = f.repo.to_str().ok_or("path")?;
    for dest in ["CLAUDE.md", ".claude/skills/check/b.txt", "claude.md"] {
        f.fails(
            &f.repo,
            &[
                "try",
                f.sess(),
                "first",
                "a1",
                "--from",
                other,
                "b.txt",
                dest,
            ],
        )?;
        assert!(!f.session.join("reviews/first").exists(), "{dest}");
    }

    std::os::unix::fs::symlink(&f.repo, f.repo.join("self"))?;
    f.commit(&f.repo, "absolute link")?;
    let second = f.root.join("second");
    let error = f.fails(&f.repo, &["start", second.to_str().ok_or("path")?, "a1"])?;
    assert!(
        error.contains("self is a symlink") && error.contains("absolute"),
        "{error}"
    );
    assert!(!second.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn session_format_protects_links_and_keeps_plain_sessions_unchanged() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["a1"])?;
    let manifest = read(&f.session, ".litze/session.json")?;
    assert!(manifest.contains("\"format\": 2") && !manifest.contains("\"links\""));
    fs::remove_dir_all(&f.session)?;

    link_agent_files(&f)?;
    f.start(&["a1"])?;
    let manifest = read(&f.session, ".litze/session.json")?;
    assert!(manifest.contains("\"format\": 3"));
    write(
        &f.session,
        ".litze/session.json",
        &manifest.replace("\"CLAUDE.md\": \"AGENTS.md\"", "\"CLAUDE.md\": \"a.txt\""),
    )?;
    let error = f.fails(&f.repo, &["status", f.sess()])?;
    assert!(error.contains("identity"), "{error}");
    Ok(())
}

#[test]
fn one_draft_can_settle_two_additions_at_the_same_place() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api", "ui"])?;
    write(&f.agent("api"), "a.txt", "one\ntwo\nthree\napi\napi\n")?;
    write(&f.agent("ui"), "a.txt", "one\ntwo\nthree\nui\n")?;
    let err = f.fails(&f.repo, &["try", f.sess(), "first", "api", "ui"])?;
    assert!(
        err.contains(
            "edit/edit on a.txt: api, ui\n    at the end of the starting version: api has lines 4-5, ui has line 4\n"
        ),
        "{err}"
    );

    // The ui draft takes the api lines, right before its own.
    let both = "one\ntwo\nthree\napi\napi\nui\n";
    write(&f.agent("ui"), "a.txt", both)?;
    let report = f.try_review("first", &["api", "ui"])?;
    assert!(
        report.contains(
            "combined text edits in a.txt\n  ui already has what api adds there (lines 4-6), so it counts once\n"
        ),
        "{report}"
    );
    assert_eq!(read(&f.session, "reviews/first/a.txt")?, both);
    f.ok(&f.repo, &["apply", f.sess(), "first"])?;
    assert_eq!(read(&f.repo, "a.txt")?, both);
    Ok(())
}

#[test]
fn diff_inside_a_copy_needs_no_names() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api", "ui"])?;
    write(&f.agent("api"), "dir/d.txt", "changed\n")?;
    f.try_review("first", &["api"])?;
    write(&f.agent("api"), "a.txt", "one\n")?;
    for flags in [&[][..], &["--edits"], &["--json"]] {
        let args = |rest: &[&'static str]| [&["diff"], rest, flags].concat();
        let named = [&["diff", f.sess(), "--agent", "api"][..], flags].concat();
        assert_eq!(
            f.ok(&f.agent("api").join("dir"), &args(&[]))?,
            f.ok(&f.repo, &named)?
        );
        let named = [&["diff", f.sess(), "first"][..], flags].concat();
        assert_eq!(
            f.ok(&f.session.join("reviews/first/dir"), &args(&[]))?,
            f.ok(&f.repo, &named)?
        );
    }
    for dir in [f.repo.clone(), f.session.clone(), f.session.join("reviews")] {
        let err = f.fails(&dir, &["diff"])?;
        assert!(err.contains("not inside an agent or review"), "{err}");
    }
    Ok(())
}

#[test]
fn diff_never_guesses_the_copy_it_is_in() -> TestResult {
    let f = Fixture::new()?;
    f.start(&["api"])?;
    // Another session inside an agent's copy stands for itself.
    let nested = f.agent("api").join("nested");
    let nested = nested.to_str().ok_or("path")?;
    fs::create_dir_all(Path::new(nested).join(".litze"))?;
    fs::copy(
        f.session.join(".litze/session.json"),
        Path::new(nested).join(".litze/session.json"),
    )?;
    let err = f.fails(Path::new(nested), &["diff"])?;
    assert!(err.contains("not inside an agent or review"), "{err}");
    fs::remove_dir_all(nested)?;

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let odd = std::ffi::OsStr::from_bytes(b"\xff");
        // Inside the api copy it's still api, whose files must be UTF-8.
        // Next to it, it's no agent.
        let inside = f.agent("api").join(odd);
        fs::create_dir(&inside)?;
        let err = f.fails(&inside, &["diff"])?;
        assert!(err.contains("is not a UTF-8 path"), "{err}");
        fs::remove_dir(&inside)?;
        let beside = f.session.join(odd).join("api");
        fs::create_dir_all(&beside)?;
        let err = f.fails(&beside, &["diff"])?;
        assert!(err.contains("not inside an agent or review"), "{err}");
    }
    Ok(())
}

#[test]
fn start_says_what_agents_need_to_know() -> TestResult {
    let f = Fixture::new()?;
    let out = f.start(&["api"])?;
    assert!(out.contains("`litze diff` there"), "{out}");
    assert!(!out.contains("mise"), "{out}");
    write(&f.repo, "mise.toml", "[tools]\n")?;
    f.commit(&f.repo, "tools")?;
    let parent = f.root.join("it's here");
    fs::create_dir(&parent)?;
    let next = parent.join("next");
    let next = next.to_str().ok_or("path")?;
    let out = f.ok(&f.repo, &["advance", f.sess(), next])?;
    assert!(
        out.contains("mise settings add trusted_config_paths '/")
            && out.contains("it'\\''s here/next'"),
        "{out}"
    );
    Ok(())
}
