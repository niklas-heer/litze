//! End-to-end tests for `litze advance`: carrying live agent work onto a new
//! `HEAD` in a fresh session, driven through the real binary against private
//! Git fixtures in temporary directories.

use std::collections::BTreeMap;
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
}

impl Fixture {
    /// A committed repository with text files, a nested file, an executable
    /// script and a `.gitignore` for generated output.
    fn new() -> Result<Self, Box<dyn Error>> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_path_buf();
        let repo = root.join("repo");
        fs::create_dir(&repo)?;
        let fixture = Self {
            repo,
            root,
            _tmp: tmp,
        };
        fixture.git(&["init", "-q"])?;
        write(&fixture.repo, "a.txt", "one\ntwo\nthree\n")?;
        write(&fixture.repo, "b.txt", "alpha\nbeta\n")?;
        write(&fixture.repo, "c.txt", "remove me\n")?;
        write(&fixture.repo, "dir/d.txt", "nested\n")?;
        write(&fixture.repo, ".gitignore", "target/\n")?;
        write(&fixture.repo, "run.sh", "#!/bin/sh\necho hi\n")?;
        set_executable(&fixture.repo.join("run.sh"), true)?;
        fixture.commit("base")?;
        Ok(fixture)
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

    fn commit(&self, message: &str) -> TestResult {
        self.git(&["add", "-A"])?;
        self.git(&["commit", "-q", "-m", message])?;
        Ok(())
    }

    /// `HEAD` and the porcelain status, which must survive any `advance`.
    fn checkout_state(&self) -> Result<String, Box<dyn Error>> {
        Ok(format!(
            "{}{}",
            self.git(&["rev-parse", "HEAD"])?,
            self.git(&["status", "--porcelain", "--untracked-files=all"])?
        ))
    }

    fn session(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn litze(&self, cwd: &Path, args: &[&str]) -> Result<Output, Box<dyn Error>> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_litze"));
        cmd.current_dir(cwd).args(args);
        isolate(&mut cmd, &self.root);
        Ok(cmd.output()?)
    }

    /// Runs a command from the repository that must succeed; returns stdout.
    fn ok(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let out = self.litze(&self.repo, args)?;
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

    /// Runs a command from `cwd` that must fail with a message on stderr.
    fn fails_in(&self, cwd: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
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
            return Err(format!("litze {args:?} failed without a message").into());
        }
        Ok(stderr)
    }

    fn start(&self, session: &str, agents: &[&str]) -> Result<PathBuf, Box<dyn Error>> {
        let path = self.session(session);
        let mut args = vec!["start", path_str(&path)?];
        args.extend_from_slice(agents);
        self.ok(&args)?;
        Ok(path)
    }

    /// Freezes a review of `agents`, applies it and commits the result.
    fn land(&self, session: &Path, review: &str, agents: &[&str]) -> TestResult {
        let mut args = vec!["try", path_str(session)?, review];
        args.extend_from_slice(agents);
        self.ok(&args)?;
        self.ok(&["apply", path_str(session)?, review])?;
        self.commit(review)
    }

    fn advance(
        &self,
        from: &Path,
        to: &Path,
        after: Option<&str>,
    ) -> Result<String, Box<dyn Error>> {
        self.ok(&advance_args(from, to, after)?)
    }

    /// An `advance` that must fail and leave the original session, the
    /// checkout and the destination untouched. Returns stderr.
    fn refused(
        &self,
        from: &Path,
        to: &Path,
        after: Option<&str>,
    ) -> Result<String, Box<dyn Error>> {
        self.refused_in(&self.repo, from, to, after)
    }

    fn refused_in(
        &self,
        cwd: &Path,
        from: &Path,
        to: &Path,
        after: Option<&str>,
    ) -> Result<String, Box<dyn Error>> {
        let session = tree_state(from)?;
        let checkout = self.checkout_state()?;
        let target = tree_state(to)?;
        let stderr = self.fails_in(cwd, &advance_args(from, to, after)?)?;
        assert_eq!(tree_state(from)?, session, "original session changed");
        assert_eq!(self.checkout_state()?, checkout, "checkout changed");
        assert_eq!(tree_state(to)?, target, "destination changed");
        Ok(stderr)
    }
}

fn advance_args<'a>(
    from: &'a Path,
    to: &'a Path,
    after: Option<&'a str>,
) -> Result<Vec<&'a str>, Box<dyn Error>> {
    let mut args = vec!["advance", path_str(from)?, path_str(to)?];
    if let Some(review) = after {
        args.extend_from_slice(&["--after", review]);
    }
    Ok(args)
}

fn path_str(path: &Path) -> Result<&str, Box<dyn Error>> {
    path.to_str().ok_or_else(|| "non-UTF-8 test path".into())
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
fn set_executable(path: &Path, executable: bool) -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let mode = if executable { 0o755 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_executable(_path: &Path, _executable: bool) -> TestResult {
    Ok(())
}

#[cfg(unix)]
fn mode(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn mode(meta: &fs::Metadata) -> u32 {
    u32::from(meta.permissions().readonly())
}

#[cfg(unix)]
fn is_executable(path: &Path) -> Result<bool, Box<dyn Error>> {
    Ok(mode(&fs::metadata(path)?) & 0o111 != 0)
}

/// Kind, mode and bytes (or link target) of every entry, by relative path.
type State = BTreeMap<PathBuf, (String, u32, Vec<u8>)>;

/// Every entry below `root` with its kind, mode and bytes; empty when `root`
/// does not exist.
fn tree_state(root: &Path) -> Result<State, Box<dyn Error>> {
    let mut state = BTreeMap::new();
    if fs::symlink_metadata(root).is_err() {
        return Ok(state);
    }
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let meta = fs::symlink_metadata(&path)?;
        let rel = path.strip_prefix(root)?.to_path_buf();
        if meta.is_dir() {
            for entry in fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
            state.insert(rel, ("dir".to_string(), mode(&meta), Vec::new()));
        } else if meta.is_file() {
            state.insert(rel, ("file".to_string(), mode(&meta), fs::read(&path)?));
        } else {
            let target = fs::read_link(&path)?;
            let target = target.to_string_lossy().as_bytes().to_vec();
            state.insert(rel, ("other".to_string(), 0, target));
        }
    }
    Ok(state)
}

fn assert_contains(haystack: &str, needles: &[&str]) {
    for needle in needles {
        assert!(
            haystack.contains(needle),
            "missing {needle:?} in:\n{haystack}"
        );
    }
}

/// The status block of one agent: from its `agent NAME:` line up to the next
/// unindented line.
fn agent_status(status: &str, agent: &str) -> String {
    let head = format!("agent {agent}:");
    let mut lines = status.lines().skip_while(|line| !line.starts_with(&head));
    let mut block: Vec<&str> = lines.next().into_iter().collect();
    block.extend(lines.take_while(|line| line.starts_with("  ")));
    block.join("\n")
}

#[test]
fn cycles_carry_live_work_and_after_keeps_later_edits() -> TestResult {
    let f = Fixture::new()?;
    let s1 = f.start("s1", &["a1", "a2"])?;
    let (a1, a2) = (s1.join("a1"), s1.join("a2"));
    write(&a1, "a.txt", "one\nTWO\nthree\n")?;
    write(&a1, "new.txt", "v1\n")?;
    write(&a2, "b.txt", "alpha\nBETA\n")?;
    fs::remove_file(a2.join("c.txt"))?;
    write(&a2, "tool.sh", "#!/bin/sh\n")?;
    set_executable(&a2.join("tool.sh"), true)?;

    // Cycle 1: land a1's frozen work, plus an unrelated commit.
    f.land(&s1, "r1", &["a1"])?;
    write(&f.repo, "dir/d.txt", "nested, upstream\n")?;
    f.commit("unrelated")?;
    // a1 keeps working: changes its new file again, deliberately reverts
    // a.txt and adds another file.
    write(&a1, "new.txt", "v2\n")?;
    write(&a1, "a.txt", "one\ntwo\nthree\n")?;
    write(&a1, "later.txt", "later\n")?;

    // Without --after, the old base is the ancestor: v1 at HEAD and v2 in
    // the workspace are two different additions.
    let s2 = f.session("s2");
    let err = f.refused(&s1, &s2, None)?;
    assert_contains(&err, &["agent a1: new.txt", "nothing was created"]);
    assert!(!err.contains("agent a2"), "a2 does not conflict:\n{err}");

    let out = f.advance(&s1, &s2, Some("r1"))?;
    assert_contains(
        &out,
        &[
            "after review r1",
            "agent a1: 3 carried path(s)",
            "agent a2: 3 carried path(s)",
            path_str(&s1.join("reviews"))?,
            path_str(&s1.join(".litze").join("reviews"))?,
        ],
    );
    let (n1, n2) = (s2.join("a1"), s2.join("a2"));
    assert_eq!(read(&n1, "a.txt")?, "one\ntwo\nthree\n", "revert kept");
    assert_eq!(read(&n1, "new.txt")?, "v2\n");
    assert_eq!(read(&n1, "later.txt")?, "later\n");
    assert_eq!(read(&n2, "a.txt")?, "one\nTWO\nthree\n", "a2 sees HEAD");
    assert_eq!(read(&n2, "new.txt")?, "v1\n");
    assert_eq!(read(&n2, "b.txt")?, "alpha\nBETA\n");
    assert!(!n2.join("c.txt").exists(), "a2's delete is carried");
    for dir in [&n1, &n2] {
        assert_eq!(read(dir, "dir/d.txt")?, "nested, upstream\n");
    }
    #[cfg(unix)]
    {
        assert!(is_executable(&n2.join("tool.sh"))?);
        assert!(is_executable(&n1.join("run.sh"))?);
    }
    assert!(fs::read_dir(s2.join("reviews"))?.next().is_none());

    let status = f.ok(&["status", path_str(&s2)?])?;
    assert_contains(
        &agent_status(&status, "a1"),
        &["modified a.txt", "modified new.txt", "added later.txt"],
    );
    assert_contains(
        &agent_status(&status, "a2"),
        &["modified b.txt", "deleted c.txt", "added tool.sh"],
    );
    assert_contains(&status, &["reviews: none"]);

    // Cycle 2: land a2, which then deliberately deletes its landed file.
    f.land(&s2, "r2", &["a2"])?;
    fs::remove_file(n2.join("b.txt"))?;
    let s3 = f.session("s3");
    f.advance(&s2, &s3, Some("r2"))?;
    let m2 = s3.join("a2");
    assert!(!m2.join("b.txt").exists(), "deliberate delete kept");
    assert!(!m2.join("c.txt").exists());
    assert_eq!(read(&s3.join("a1"), "new.txt")?, "v2\n");
    let status = f.ok(&["status", path_str(&s3)?])?;
    assert_eq!(
        agent_status(&status, "a2").lines().count(),
        2,
        "a2 only deletes b.txt:\n{status}"
    );
    assert_contains(&agent_status(&status, "a2"), &["deleted b.txt"]);

    // Cycle 3: land a1; afterwards it carries nothing.
    f.land(&s3, "r3", &["a1"])?;
    let s4 = f.session("s4");
    let out = f.advance(&s3, &s4, Some("r3"))?;
    assert_contains(
        &out,
        &["agent a1: 0 carried path(s)", "agent a2: 1 carried path(s)"],
    );
    assert_eq!(read(&s4.join("a1"), "a.txt")?, "one\ntwo\nthree\n");
    // Every earlier session still holds its reviews and workspaces.
    for (session, review) in [(&s1, "r1"), (&s2, "r2"), (&s3, "r3")] {
        f.ok(&["diff", path_str(session)?, review])?;
    }
    assert_eq!(read(&a1, "new.txt")?, "v2\n");
    Ok(())
}

#[test]
fn conflicts_name_every_agent_and_path() -> TestResult {
    let f = Fixture::new()?;
    let s1 = f.start("s1", &["a1", "a2", "a3", "a4"])?;
    write(&s1.join("a1"), "a.txt", "agent\n")?;
    fs::remove_file(s1.join("a2").join("b.txt"))?;
    write(&s1.join("a3"), "c.txt", "agent\n")?;
    write(&s1.join("a3"), "fresh.txt", "agent\n")?;
    write(&s1.join("a4"), "dir/d.txt", "unrelated to HEAD\n")?;

    write(&f.repo, "a.txt", "upstream\n")?;
    write(&f.repo, "b.txt", "upstream\n")?;
    fs::remove_file(f.repo.join("c.txt"))?;
    write(&f.repo, "fresh.txt", "upstream\n")?;
    f.commit("upstream")?;

    let err = f.refused(&s1, &f.session("s2"), None)?;
    assert_contains(
        &err,
        &[
            "agent a1: a.txt: the agent and HEAD both changed it",
            "agent a2: b.txt: the agent deleted it, HEAD changed it",
            "agent a3: c.txt: the agent changed it, HEAD deleted it",
            "agent a3: fresh.txt: the agent and HEAD both added it",
        ],
    );
    assert!(!err.contains("a4"), "a4 does not conflict:\n{err}");
    Ok(())
}

#[test]
fn identical_changes_converge_and_unrelated_changes_flow_in() -> TestResult {
    let f = Fixture::new()?;
    let s1 = f.start("s1", &["a1"])?;
    let a1 = s1.join("a1");
    write(&a1, "a.txt", "same\n")?;
    fs::remove_file(a1.join("c.txt"))?;
    write(&a1, "added.txt", "same\n")?;

    write(&f.repo, "a.txt", "same\n")?;
    fs::remove_file(f.repo.join("c.txt"))?;
    write(&f.repo, "added.txt", "same\n")?;
    write(&f.repo, "b.txt", "upstream\n")?;
    f.commit("same work")?;

    let s2 = f.session("s2");
    let out = f.advance(&s1, &s2, None)?;
    assert_contains(&out, &["agent a1: 0 carried path(s)"]);
    let n1 = s2.join("a1");
    assert_eq!(read(&n1, "a.txt")?, "same\n");
    assert_eq!(read(&n1, "b.txt")?, "upstream\n");
    assert!(!n1.join("c.txt").exists());
    let status = f.ok(&["status", path_str(&s2)?])?;
    assert_contains(&status, &["agent a1: 0 changed path(s)"]);
    Ok(())
}

#[cfg(unix)]
#[test]
fn executable_bits_and_deletes_follow_three_way_rules() -> TestResult {
    let f = Fixture::new()?;
    let s1 = f.start("s1", &["a1", "a2"])?;
    let (a1, a2) = (s1.join("a1"), s1.join("a2"));
    write(&a1, "b.txt", "agent content\n")?;
    write(&a1, "bin/tool", "#!/bin/sh\n")?;
    set_executable(&a1.join("bin/tool"), true)?;
    fs::remove_file(a2.join("c.txt"))?;
    fs::remove_file(a2.join("dir/d.txt"))?;

    // HEAD makes b.txt executable and changes the file a2 deleted.
    set_executable(&f.repo.join("b.txt"), true)?;
    write(&f.repo, "dir/d.txt", "upstream\n")?;
    f.commit("mode and edit")?;

    let s2 = f.session("s2");
    let err = f.refused(&s1, &s2, None)?;
    assert_contains(
        &err,
        &["agent a2: dir/d.txt: the agent deleted it, HEAD changed it"],
    );
    assert!(!err.contains("agent a1"), "{err}");

    // Settle by restoring the file in a2; the bytes and the mode of b.txt
    // merge separately.
    write(&a2, "dir/d.txt", "nested\n")?;
    f.advance(&s1, &s2, None)?;
    let (n1, n2) = (s2.join("a1"), s2.join("a2"));
    assert_eq!(read(&n1, "b.txt")?, "agent content\n");
    assert!(
        is_executable(&n1.join("b.txt"))?,
        "HEAD's mode joins a1's bytes"
    );
    assert!(
        is_executable(&n1.join("bin/tool"))?,
        "new file keeps its mode"
    );
    assert!(!is_executable(&n2.join("dir/d.txt"))?);
    assert_eq!(read(&n2, "dir/d.txt")?, "upstream\n");
    assert!(!n2.join("c.txt").exists(), "unopposed delete is carried");
    let status = f.ok(&["status", path_str(&s2)?])?;
    assert_contains(
        &agent_status(&status, "a1"),
        &["modified b.txt", "added bin/tool"],
    );
    assert_contains(&agent_status(&status, "a2"), &["deleted c.txt"]);
    Ok(())
}

#[test]
fn newly_ignored_additions_are_refused_not_dropped() -> TestResult {
    let f = Fixture::new()?;
    let s1 = f.start("s1", &["a1", "a2"])?;
    write(&s1.join("a1"), "gen/out.txt", "generated by hand\n")?;
    write(&s1.join("a2"), "kept.txt", "kept\n")?;
    write(&f.repo, ".gitignore", "target/\ngen/\n")?;
    f.commit("ignore gen")?;

    let err = f.refused(&s1, &f.session("s2"), None)?;
    assert_contains(&err, &["agent a1: gen/out.txt", ".gitignore"]);
    assert!(!err.contains("a2"), "{err}");
    Ok(())
}

#[test]
fn shape_and_case_problems_are_refused() -> TestResult {
    let f = Fixture::new()?;
    let s1 = f.start("s1", &["a1", "a2"])?;
    write(&s1.join("a1"), "x", "a file\n")?;
    write(&s1.join("a2"), "Notes.md", "agent\n")?;
    write(&f.repo, "x/y", "a directory\n")?;
    write(&f.repo, "notes.md", "upstream\n")?;
    f.commit("shapes")?;

    let err = f.refused(&s1, &f.session("s2"), None)?;
    assert_contains(
        &err,
        &[
            "agent a1: x",
            "directory",
            "agent a2:",
            "differ only in case",
        ],
    );
    Ok(())
}

#[test]
fn refusals_leave_everything_untouched() -> TestResult {
    let f = Fixture::new()?;
    let s1 = f.start("s1", &["a1"])?;
    write(&s1.join("a1"), "a.txt", "agent\n")?;
    f.ok(&["try", path_str(&s1)?, "r1", "a1"])?;

    // The destination exists, even as an empty directory or a file.
    let taken = f.session("taken");
    write(&taken, "keep.txt", "mine\n")?;
    assert_contains(&f.refused(&s1, &taken, None)?, &["already exists"]);
    fs::write(f.session("file"), "mine\n")?;
    assert_contains(
        &f.refused(&s1, &f.session("file"), None)?,
        &["already exists"],
    );
    assert_contains(&f.refused(&s1, &s1, None)?, &["already exists"]);

    // The destination lies in the checkout or the original session.
    assert_contains(
        &f.refused(&s1, &f.repo.join("next"), None)?,
        &["outside the repository"],
    );
    assert_contains(
        &f.refused(&s1, &s1.join("next"), None)?,
        &["outside the original session"],
    );
    assert_contains(
        &f.refused(&s1, &s1.join("reviews").join("next"), None)?,
        &["outside the original session"],
    );
    assert!(f.refused(&s1, &f.session("bad name"), None).is_ok());

    // Not run from the original repository root.
    let next = f.session("next");
    assert_contains(
        &f.refused_in(&f.repo.join("dir"), &s1, &next, None)?,
        &["not the root"],
    );
    let other = f.root.join("other");
    fs::create_dir(&other)?;
    let mut init = Command::new("git");
    init.current_dir(&other).args(["init", "-q"]);
    isolate(&mut init, &f.root);
    assert!(init.status()?.success());
    write(&other, "f", "f\n")?;
    for args in [&["add", "-A"][..], &["commit", "-q", "-m", "other"][..]] {
        let mut git = Command::new("git");
        git.current_dir(&other).args(args);
        isolate(&mut git, &f.root);
        assert!(git.status()?.success());
    }
    assert_contains(
        &f.refused_in(&other, &s1, &next, None)?,
        &["repository this session started in"],
    );

    // --after names an unknown review, or one that HEAD does not hold.
    assert_contains(
        &f.refused(&s1, &next, Some("missing"))?,
        &["does not exist"],
    );
    assert_contains(
        &f.refused(&s1, &next, Some("r1"))?,
        &["--after r1", "does not hold the frozen result at a.txt"],
    );
    // Applied but changed before the commit: still not the frozen result.
    f.ok(&["apply", path_str(&s1)?, "r1"])?;
    write(&f.repo, "a.txt", "edited before commit\n")?;
    f.commit("not quite r1")?;
    assert_contains(
        &f.refused(&s1, &next, Some("r1"))?,
        &["--after r1", "does not hold the frozen result at a.txt"],
    );

    // An unreadable workspace is named.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("a.txt", s1.join("a1").join("link"))?;
        assert_contains(
            &f.refused(&s1, &next, None)?,
            &["agent a1: cannot read", "symlink"],
        );
        fs::remove_file(s1.join("a1").join("link"))?;
    }

    // A damaged original session is refused too.
    let file = s1.join(".litze").join("session.json");
    let original = fs::read_to_string(&file)?;
    fs::write(&file, original.replacen("\"a1\"", "\"a9\"", 1))?;
    assert_contains(&f.refused(&s1, &next, None)?, &["identity"]);
    fs::write(&file, original)?;
    assert_eq!(read(&taken, "keep.txt")?, "mine\n");
    Ok(())
}

#[test]
fn two_reviews_one_partial_commit_and_newly_ignored_addition() -> TestResult {
    let f = Fixture::new()?;
    let old = f.start("old", &["api", "ui"])?;
    let next = f.session("next");
    let api = old.join("api");
    let ui = old.join("ui");
    write(&api, "new.rs", "first")?;
    write(&api, "a.txt", "uncommitted")?;
    write(&ui, "b.txt", "panel")?;
    for agent in ["api", "ui"] {
        f.ok(&["try", path_str(&old)?, agent, agent])?;
        f.ok(&["apply", path_str(&old)?, agent])?;
    }
    f.git(&["add", "new.rs", "b.txt"])?;
    f.git(&["commit", "-qm", "some paths"])?;
    write(&api, ".gitignore", "target/\nnew.rs\n")?;
    write(&api, "new.rs", "second")?;
    write(&api, "a.txt", "revised")?;
    write(&ui, "b.txt", "next panel")?;
    f.ok(&[
        "advance",
        path_str(&old)?,
        path_str(&next)?,
        "--after",
        "api",
        "--after",
        "ui",
    ])?;
    for (path, text) in [
        ("api/new.rs", "second"),
        ("api/a.txt", "revised"),
        ("ui/b.txt", "next panel"),
        ("ui/new.rs", "first"),
    ] {
        assert_eq!(fs::read_to_string(next.join(path))?, text);
    }
    Ok(())
}

/// A fixture whose `cfg.txt` holds two independent settings on one line.
fn shared_fixture() -> Result<Fixture, Box<dyn Error>> {
    let f = Fixture::new()?;
    write(&f.repo, "cfg.txt", "x=1 y=2\n")?;
    f.commit("settings")?;
    Ok(f)
}

/// The combined result of a1 changing `x` and a2 changing `y` in one line,
/// frozen as `review` and committed, plus a2's change to `b.txt` left
/// uncommitted as a partial commit.
fn land_shared(f: &Fixture, session: &Path, review: &str) -> TestResult {
    write(&session.join("a1"), "cfg.txt", "x=2 y=2\n")?;
    write(&session.join("a2"), "cfg.txt", "x=1 y=3\n")?;
    write(&session.join("a2"), "b.txt", "alpha\nBETA\n")?;
    f.ok(&["try", path_str(session)?, review, "a1", "a2"])?;
    f.ok(&["apply", path_str(session)?, review])?;
    assert_eq!(read(&f.repo, "cfg.txt")?, "x=2 y=3\n", "try combines");
    f.git(&["add", "cfg.txt"])?;
    f.git(&["commit", "-qm", review])?;
    f.git(&["checkout", "--", "b.txt"])?;
    Ok(())
}

#[test]
fn shared_frozen_result_keeps_each_agents_later_draft() -> TestResult {
    let f = shared_fixture()?;
    let s1 = f.start("s1", &["a1", "a2"])?;
    land_shared(&f, &s1, "r1")?;
    // a1 changes x again after the review; a2 stops.
    write(&s1.join("a1"), "cfg.txt", "x=4 y=2\n")?;

    // Without --after, the old base is the ancestor: a1 and HEAD both
    // changed x, differently. a2's frozen y already matches HEAD.
    let s2 = f.session("s2");
    let err = f.refused(&s1, &s2, None)?;
    assert_contains(
        &err,
        &[
            "agent a1: cfg.txt",
            "line 1 of the starting version: the agent has line 1, HEAD has line 1",
            "nothing was created",
        ],
    );
    assert!(!err.contains("agent a2"), "{err}");

    let out = f.advance(&s1, &s2, Some("r1"))?;
    assert_contains(
        &out,
        &[
            "after review r1",
            "agent a1: 1 carried path(s)",
            "combined with independent changes at HEAD: cfg.txt",
            "agent a2: 1 carried path(s)",
        ],
    );
    let (n1, n2) = (s2.join("a1"), s2.join("a2"));
    assert_eq!(read(&n1, "cfg.txt")?, "x=4 y=3\n", "later x, committed y");
    assert_eq!(read(&n2, "cfg.txt")?, "x=2 y=3\n", "a2 sees HEAD");
    assert_eq!(
        read(&n2, "b.txt")?,
        "alpha\nBETA\n",
        "uncommitted path kept"
    );
    let status = f.ok(&["status", path_str(&s2)?])?;
    assert_contains(&agent_status(&status, "a1"), &["modified cfg.txt"]);
    assert_contains(&agent_status(&status, "a2"), &["modified b.txt"]);
    assert!(!agent_status(&status, "a2").contains("cfg.txt"), "{status}");
    Ok(())
}

#[test]
fn shared_frozen_result_carries_reverts_and_unchanged_agents() -> TestResult {
    let f = shared_fixture()?;
    let s1 = f.start("s1", &["a1", "a2"])?;
    land_shared(&f, &s1, "r1")?;
    // a1 deliberately reverts its x; a2 keeps its frozen draft.
    write(&s1.join("a1"), "cfg.txt", "x=1 y=2\n")?;

    let s2 = f.session("s2");
    f.advance(&s1, &s2, Some("r1"))?;
    assert_eq!(read(&s2.join("a1"), "cfg.txt")?, "x=1 y=3\n", "revert kept");
    assert_eq!(read(&s2.join("a2"), "cfg.txt")?, "x=2 y=3\n");
    Ok(())
}

#[test]
fn shared_frozen_result_refuses_later_overlap_without_writing() -> TestResult {
    let f = shared_fixture()?;
    let s1 = f.start("s1", &["a1", "a2"])?;
    land_shared(&f, &s1, "r1")?;
    // a1 now changes y, which a2 changed and HEAD holds.
    write(&s1.join("a1"), "cfg.txt", "x=2 y=5\n")?;
    let err = f.refused(&s1, &f.session("s2"), Some("r1"))?;
    assert_contains(&err, &["agent a1: cfg.txt", "nothing was created"]);
    assert!(!err.contains("agent a2"), "{err}");
    Ok(())
}

#[test]
fn shared_frozen_history_advances_across_cycles() -> TestResult {
    let f = shared_fixture()?;
    let s1 = f.start("s1", &["a1", "a2"])?;
    land_shared(&f, &s1, "r1")?;
    write(&s1.join("a1"), "cfg.txt", "x=4 y=2\n")?;
    let s2 = f.session("s2");
    f.advance(&s1, &s2, Some("r1"))?;

    // Cycle 2: both agents change cfg.txt again and land it combined.
    write(&s2.join("a2"), "cfg.txt", "x=2 y=6\n")?;
    f.land(&s2, "r2", &["a1", "a2"])?;
    assert_eq!(read(&f.repo, "cfg.txt")?, "x=4 y=6\n");
    write(&s2.join("a1"), "cfg.txt", "x=7 y=3\n")?;

    let s3 = f.session("s3");
    f.advance(&s2, &s3, Some("r2"))?;
    assert_eq!(read(&s3.join("a1"), "cfg.txt")?, "x=7 y=6\n");
    assert_eq!(read(&s3.join("a2"), "cfg.txt")?, "x=4 y=6\n");
    for (session, review) in [(&s1, "r1"), (&s2, "r2")] {
        f.ok(&["diff", path_str(session)?, review])?;
    }
    Ok(())
}

#[test]
fn ambiguous_frozen_ancestors_are_refused() -> TestResult {
    let f = shared_fixture()?;
    let s1 = f.start("s1", &["a1", "a2"])?;
    land_shared(&f, &s1, "r1")?;
    // a1 alone later freezes HEAD's line: both reviews' results match HEAD,
    // but a1's frozen versions differ.
    write(&s1.join("a1"), "cfg.txt", "x=2 y=3\n")?;
    f.ok(&["try", path_str(&s1)?, "r2", "a1"])?;
    let next = f.session("next");
    let err = f.fails_in(
        &f.repo,
        &[
            "advance",
            path_str(&s1)?,
            path_str(&next)?,
            "--after",
            "r1",
            "--after",
            "r2",
        ],
    )?;
    assert_contains(&err, &["ambiguous", "cfg.txt"]);
    assert!(!next.exists(), "nothing was created");
    // Each review alone is unambiguous.
    f.advance(&s1, &next, Some("r2"))?;
    assert_eq!(read(&next.join("a1"), "cfg.txt")?, "x=2 y=3\n");
    Ok(())
}

#[cfg(unix)]
#[test]
fn independent_head_changes_combine_with_live_text() -> TestResult {
    let f = Fixture::new()?;
    write(&f.repo, "bin.dat", "head\0middle\0tail\n")?;
    f.commit("binary")?;
    let s1 = f.start("s1", &["a1", "a2"])?;
    let (a1, a2) = (s1.join("a1"), s1.join("a2"));
    write(&a1, "a.txt", "ONE\ntwo\nthree\n")?;
    write(&a2, "bin.dat", "HEAD\0middle\0tail\n")?;

    // HEAD changes another line and the mode of a.txt, and the other end of
    // the binary file.
    write(&f.repo, "a.txt", "one\ntwo\nTHREE\n")?;
    set_executable(&f.repo.join("a.txt"), true)?;
    write(&f.repo, "bin.dat", "head\0middle\0TAIL\n")?;
    f.commit("upstream")?;

    // Binary bytes never combine.
    let s2 = f.session("s2");
    let err = f.refused(&s1, &s2, None)?;
    assert_contains(
        &err,
        &["agent a2: bin.dat: the agent and HEAD both changed it"],
    );
    assert!(!err.contains("agent a1"), "{err}");

    write(&a2, "bin.dat", "head\0middle\0tail\n")?;
    let out = f.advance(&s1, &s2, None)?;
    assert_contains(
        &out,
        &[
            "agent a1: 1 carried path(s)",
            "combined with independent changes at HEAD: a.txt",
        ],
    );
    let n1 = s2.join("a1");
    assert_eq!(read(&n1, "a.txt")?, "ONE\ntwo\nTHREE\n");
    assert!(is_executable(&n1.join("a.txt"))?, "HEAD's mode is kept");

    // Overlapping changes to the same line still conflict.
    write(&a1, "a.txt", "one\ntwo\nthr33\n")?;
    let err = f.refused(&s1, &f.session("s3"), None)?;
    assert_contains(
        &err,
        &["agent a1: a.txt: the agent and HEAD both changed it"],
    );
    Ok(())
}

#[test]
fn advance_says_where_one_side_already_had_the_others_lines() -> TestResult {
    let f = Fixture::new()?;
    let s1 = f.start("s1", &["a1", "a2", "a3"])?;
    let added = |name: &str, lines: &str| {
        write(
            &s1.join(name),
            "a.txt",
            &format!("one\ntwo\nthree\n{lines}"),
        )
    };
    added("a1", "head\nmine\n")?;
    added("a2", "he\n")?;
    added("a3", "mine\nhead\n")?;
    write(&f.repo, "a.txt", "one\ntwo\nthree\nhead\n")?;
    f.commit("upstream")?;

    // Another line, or lines before the one at HEAD, stay a conflict.
    let err = f.refused(&s1, &f.session("s2"), None)?;
    assert_contains(&err, &["agent a2: a.txt: ", "agent a3: a.txt: "]);
    assert!(!err.contains("agent a1"), "{err}");

    added("a2", "")?;
    added("a3", "head\n")?;
    let s2 = f.session("s2");
    let out = f.advance(&s1, &s2, None)?;
    assert_contains(
        &out,
        &["  a.txt: the agent already has what HEAD adds there (lines 4-5), so it counts once\n"],
    );
    assert_eq!(
        read(&s2.join("a1"), "a.txt")?,
        "one\ntwo\nthree\nhead\nmine\n"
    );
    assert_eq!(read(&s2.join("a3"), "a.txt")?, "one\ntwo\nthree\nhead\n");

    // The other way round nothing is left to carry, but it's still said.
    write(&f.repo, "a.txt", "one\ntwo\nthree\nhead\nmine\nmore\n")?;
    f.commit("upstream again")?;
    let s3 = f.session("s3");
    let out = f.advance(&s1, &s3, None)?;
    assert_contains(
        &out,
        &[
            "agent a1: 0 carried path(s)",
            "  a.txt: HEAD already has what the agent adds there (lines 4-6), so it counts once\n",
        ],
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn advance_takes_symlinks_from_head_and_refuses_edits_in_their_place() -> TestResult {
    use std::os::unix::fs::symlink;
    let f = Fixture::new()?;
    symlink("a.txt", f.repo.join("link"))?;
    f.commit("link")?;
    let old = f.start("old", &["api", "ui"])?;
    write(&old.join("api"), "link", "one\ntwo\nthree\nfour\n")?;
    write(&old.join("ui"), "dir/d.txt", "mine\n")?;

    // HEAD retargets one link, turns another path into one and adds a third.
    fs::remove_file(f.repo.join("link"))?;
    symlink("b.txt", f.repo.join("link"))?;
    fs::remove_file(f.repo.join("c.txt"))?;
    symlink("run.sh", f.repo.join("c.txt"))?;
    symlink("dir", f.repo.join("shortcut"))?;
    f.commit("move links")?;
    let next = f.session("next");
    f.ok(&["advance", path_str(&old)?, path_str(&next)?])?;
    for agent in ["api", "ui"] {
        for (path, target) in [("link", "b.txt"), ("c.txt", "run.sh"), ("shortcut", "dir")] {
            assert_eq!(
                fs::read_link(next.join(agent).join(path))?,
                Path::new(target)
            );
        }
    }
    assert_eq!(read(&next, "api/a.txt")?, "one\ntwo\nthree\nfour\n");
    assert_eq!(read(&next, "ui/shortcut/d.txt")?, "mine\n");

    // Work that would land on or below a new link stops the advance.
    write(&next.join("api"), "notes/plan.md", "api\n")?;
    write(&next.join("ui"), "extra", "ui\n")?;
    symlink("dir", f.repo.join("notes"))?;
    symlink("a.txt", f.repo.join("extra"))?;
    f.commit("more links")?;
    let last = f.session("last");
    let error = f.fails_in(&f.repo, &["advance", path_str(&next)?, path_str(&last)?])?;
    assert_contains(
        &error,
        &[
            "agent api: notes/plan.md: the agent changed this path, HEAD has a symlink there",
            "agent ui: extra: the agent changed this path, HEAD has a symlink there",
        ],
    );
    assert!(!last.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_symlink_at_head_does_not_count_as_a_deletion() -> TestResult {
    let f = Fixture::new()?;
    let old = f.start("old", &["api"])?;
    fs::remove_file(old.join("api/c.txt"))?;
    f.ok(&["try", path_str(&old)?, "gone", "api"])?;
    fs::remove_file(f.repo.join("c.txt"))?;
    std::os::unix::fs::symlink("a.txt", f.repo.join("c.txt"))?;
    f.commit("link instead")?;

    let next = f.session("next");
    assert_contains(
        &f.refused(&old, &next, None)?,
        &["agent api: c.txt", "HEAD has a symlink there"],
    );
    assert_contains(
        &f.refused(&old, &next, Some("gone"))?,
        &["--after gone", "does not hold the frozen result at c.txt"],
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_symlinked_parent_at_head_does_not_undo_a_deletion() -> TestResult {
    let f = Fixture::new()?;
    let old = f.start("old", &["api"])?;
    fs::remove_file(old.join("api/dir/d.txt"))?;
    f.ok(&["try", path_str(&old)?, "gone", "api"])?;
    fs::rename(f.repo.join("dir"), f.repo.join("real"))?;
    std::os::unix::fs::symlink("real", f.repo.join("dir"))?;
    f.commit("move behind a link")?;

    let next = f.session("next");
    assert_contains(
        &f.refused(&old, &next, None)?,
        &["agent api: dir/d.txt", "HEAD has a symlink there"],
    );
    assert_contains(
        &f.refused(&old, &next, Some("gone"))?,
        &[
            "--after gone",
            "does not hold the frozen result at dir/d.txt",
        ],
    );
    // Restoring the file settles it: the agent no longer changes the path.
    write(&old.join("api"), "dir/d.txt", "nested\n")?;
    f.ok(&["advance", path_str(&old)?, path_str(&next)?])?;
    assert_eq!(read(&next, "api/dir/d.txt")?, "nested\n");
    Ok(())
}
