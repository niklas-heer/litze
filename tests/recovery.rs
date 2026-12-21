//! Black-box tests for an interrupted `litze apply` and `litze recover`,
//! driven through the real binary against private Git fixtures.
//!
//! The binary has no fault injection, so these tests stop an apply midway
//! the way the world can: a directory it must write into is read-only. The
//! unit tests of the apply module kill the process at every step instead.

#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

type TestResult = Result<(), Box<dyn Error>>;

const JOURNAL: &str = ".litze/pending-apply.json";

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
    /// A committed repository and a session whose review `r1` edits
    /// `a.txt`, deletes `c.txt`, adds `dir/new.txt` and an executable
    /// `dir/tool.sh`, and edits `z.txt`, in that order.
    fn new() -> Result<Self, Box<dyn Error>> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_path_buf();
        let repo = root.join("repo");
        fs::create_dir(&repo)?;
        let f = Self {
            session: root.join("sess"),
            repo,
            root,
            _tmp: tmp,
        };
        f.git(&["init", "-q"])?;
        write(&f.repo, "a.txt", "one\n")?;
        write(&f.repo, "c.txt", "remove me\n")?;
        write(&f.repo, "dir/d.txt", "nested\n")?;
        write(&f.repo, "z.txt", "last\n")?;
        f.git(&["add", "-A"])?;
        f.git(&["commit", "-q", "-m", "base"])?;

        f.ok(&["start", f.sess(), "a1"])?;
        let agent = f.session.join("a1");
        write(&agent, "a.txt", "ONE\n")?;
        fs::remove_file(agent.join("c.txt"))?;
        write(&agent, "dir/new.txt", "fresh\n")?;
        write(&agent, "dir/tool.sh", "#!/bin/sh\necho tool\n")?;
        fs::set_permissions(agent.join("dir/tool.sh"), fs::Permissions::from_mode(0o755))?;
        write(&agent, "z.txt", "LAST\n")?;
        f.ok(&["try", f.sess(), "r1", "a1"])?;
        Ok(f)
    }

    fn sess(&self) -> &str {
        self.session.to_str().unwrap_or_default()
    }

    fn git(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let mut cmd = Command::new("git");
        cmd.current_dir(&self.repo).args(args);
        isolate(&mut cmd, &self.root);
        let out = cmd.output()?;
        if !out.status.success() {
            return Err(format!("git {args:?} failed: {}", text(&out.stderr)).into());
        }
        Ok(text(&out.stdout))
    }

    fn litze(&self, args: &[&str]) -> Result<Output, Box<dyn Error>> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_litze"));
        cmd.current_dir(&self.repo).args(args);
        isolate(&mut cmd, &self.root);
        Ok(cmd.output()?)
    }

    fn ok(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let out = self.litze(args)?;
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

    fn fails(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let out = self.litze(args)?;
        if out.status.success() {
            return Err(format!(
                "litze {args:?} unexpectedly succeeded: {}",
                text(&out.stdout)
            )
            .into());
        }
        Ok(text(&out.stderr))
    }

    fn pending(&self) -> bool {
        self.session.join(JOURNAL).exists()
    }

    fn read(&self, rel: &str) -> Result<String, Box<dyn Error>> {
        Ok(fs::read_to_string(self.repo.join(rel))?)
    }

    /// Starts `apply` with `dir/` read-only, so it stops after changing
    /// `a.txt` and deleting `c.txt`. Returns false when the directory stays
    /// writable, for example as root, and the test cannot run.
    fn interrupt(&self) -> Result<bool, Box<dyn Error>> {
        let dir = self.repo.join("dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555))?;
        if fs::write(dir.join("probe"), "").is_ok() {
            fs::remove_file(dir.join("probe"))?;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
            return Ok(false);
        }
        let stderr = self.fails(&["apply", self.sess(), "r1"]);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
        let stderr = stderr?;
        assert!(
            stderr.contains("litze recover"),
            "no recover hint:\n{stderr}"
        );
        assert!(
            self.pending(),
            "the journal must stay after an interruption"
        );
        assert_eq!(self.read("a.txt")?, "ONE\n");
        assert!(!self.repo.join("c.txt").exists());
        assert!(!self.repo.join("dir/new.txt").exists());
        assert_eq!(self.read("z.txt")?, "last\n");
        Ok(true)
    }

    fn assert_applied(&self) -> TestResult {
        assert_eq!(self.read("a.txt")?, "ONE\n");
        assert!(!self.repo.join("c.txt").exists());
        assert_eq!(self.read("dir/new.txt")?, "fresh\n");
        assert_eq!(self.read("dir/tool.sh")?, "#!/bin/sh\necho tool\n");
        let mode = fs::metadata(self.repo.join("dir/tool.sh"))?
            .permissions()
            .mode();
        assert!(mode & 0o100 != 0, "dir/tool.sh lost its executable bit");
        assert_eq!(self.read("z.txt")?, "LAST\n");
        assert!(!self.pending(), "the journal must go after success");
        assert_eq!(self.git(&["diff", "--cached", "--name-only"])?, "");
        let status = self.git(&["status", "--porcelain", "--untracked-files=all"])?;
        assert!(
            !status.contains(".litze-apply-"),
            "temporary files remain:\n{status}"
        );
        Ok(())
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

#[test]
fn apply_leaves_no_journal_and_recover_needs_one() -> TestResult {
    let f = Fixture::new()?;
    let diff = f.ok(&["diff", f.sess(), "r1"])?;
    assert!(diff.contains("new file mode 100755"), "diff:\n{diff}");
    f.ok(&["apply", f.sess(), "r1"])?;
    f.assert_applied()?;
    let stderr = f.fails(&["recover", f.sess(), "r1"])?;
    assert!(stderr.contains("nothing to recover"), "{stderr}");
    Ok(())
}

#[test]
fn recover_finishes_an_interrupted_apply() -> TestResult {
    let f = Fixture::new()?;
    write(&f.repo, "notes.txt", "untracked\n")?;
    if !f.interrupt()? {
        return Ok(());
    }
    let stderr = f.fails(&["apply", f.sess(), "r1"])?;
    assert!(stderr.contains("interrupted"), "{stderr}");
    assert!(f.pending());

    let status: serde_json::Value =
        serde_json::from_str(&f.ok(&["status", "--json", f.sess()])?)?;
    assert_eq!(status.get("pending_review"), Some(&serde_json::json!("r1")));
    f.fails(&["try", f.sess(), "other", "api"])?;
    f.fails(&["advance", f.sess(), "../next"])?;
    let out = f.ok(&["recover", f.sess(), "r1"])?;
    assert!(out.contains("applied review r1"), "{out}");
    f.assert_applied()?;
    assert_eq!(f.read("notes.txt")?, "untracked\n");
    Ok(())
}

#[test]
fn recover_refuses_other_changes_and_another_review() -> TestResult {
    let f = Fixture::new()?;
    f.ok(&["try", f.sess(), "r2", "a1"])?;
    if !f.interrupt()? {
        return Ok(());
    }
    let stderr = f.fails(&["recover", f.sess(), "r2"])?;
    assert!(stderr.contains("review r1"), "{stderr}");

    // Someone else writes a pending path: recover changes nothing.
    write(&f.repo, "dir/new.txt", "theirs\n")?;
    let stderr = f.fails(&["recover", f.sess(), "r1"])?;
    assert!(stderr.contains("dir/new.txt"), "{stderr}");
    assert_eq!(f.read("z.txt")?, "last\n");
    assert!(f.pending());
    fs::remove_file(f.repo.join("dir/new.txt"))?;

    // A finished path edited again is refused too: recover never rolls back.
    write(&f.repo, "a.txt", "edited later\n")?;
    let stderr = f.fails(&["recover", f.sess(), "r1"])?;
    assert!(stderr.contains("a.txt"), "{stderr}");
    assert_eq!(f.read("a.txt")?, "edited later\n");
    write(&f.repo, "a.txt", "ONE\n")?;

    f.ok(&["recover", f.sess(), "r1"])?;
    f.assert_applied()
}

#[test]
fn recover_keeps_the_index() -> TestResult {
    let f = Fixture::new()?;
    write(&f.repo, "staged.txt", "staged\n")?;
    f.git(&["add", "staged.txt"])?;
    if !f.interrupt()? {
        return Ok(());
    }
    let index = f.git(&["ls-files", "--stage"])?;
    f.ok(&["recover", f.sess(), "r1"])?;
    assert_eq!(f.git(&["ls-files", "--stage"])?, index);
    assert_eq!(f.git(&["diff", "--cached", "--name-only"])?, "staged.txt\n");
    Ok(())
}
