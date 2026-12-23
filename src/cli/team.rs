//! Team commands: give several agents full copies of one Git checkout, freeze
//! a selection of their work into a review, inspect it and apply it back.
//!
//! # Session layout
//!
//! ```text
//! SESSION/
//!   AGENT/...                    writable copy of HEAD for each agent
//!   reviews/REVIEW/...           disposable copy of a frozen candidate, for tests
//!   .litze/                      private metadata (mode 0700 on Unix)
//!     session.json               repository, commit, agents and base manifest
//!     blobs/BLOB-ID              content-addressed bytes of base and edited files
//!     reviews/REVIEW/review.json frozen review inputs and result
//! ```
//!
//! A review records each selected agent's sparse edits against the base, any
//! `--from` file with its provenance, the candidate ID and the result. `diff`
//! and `apply` rebuild the candidate from these records alone: they verify
//! every blob, revision and the candidate ID, and never read an agent
//! workspace or a borrowed repository.
//!
//! Core IDs bind paths and bytes but not modes. Each manifest therefore also
//! carries a CLI identity (see `identity`) over all its fields, including
//! executable bits, provenance and, for a review, the session identity.
//! Opening a session or loading a review recomputes it and refuses a mismatch.
//!
//! # Limits
//!
//! - Trusted local, single-user use. Pause the agents while `try` captures
//!   their workspaces, and keep the original checkout idle during `apply`.
//! - Edits cover regular files only. Symlinks tracked at the base are carried
//!   unchanged (see `links`). Changing the executable bit of a tracked file is
//!   refused. A rename is recorded as a deletion plus an addition.
//! - `apply` writes files one by one. A crash or power loss can leave it
//!   partly applied. Use recover to finish an interrupted apply. Neither
//!   command stages or commits.

mod advance;
mod apply;
mod diff;
mod files;
mod identity;
mod links;
mod places;
mod report;
mod status;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use litze::{
    BlobId, Candidate, CandidateId, Change, ComposeError, Conflict, ConflictKind, Edit, RevisionId,
    Snapshot, TreeId, compose_text, replay_text,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use identity::Digest;
use links::Links;

/// One regular file: its bytes and whether it is executable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    bytes: Vec<u8>,
    executable: bool,
}

/// Every file of a checkout, by relative `/`-separated path.
type Tree = BTreeMap<String, File>;

/// Edits against a base: the new file, or `None` for a deletion.
type Edits = BTreeMap<String, Option<File>>;

const META: &str = ".litze";
const REVIEWS: &str = "reviews";
const BLOBS: &str = "blobs";
const SESSION_FILE: &str = "session.json";
const REVIEW_FILE: &str = "review.json";
const SESSION_FORMAT: u32 = 2;
/// Sessions whose base has symlinks. Builds that would drop them refuse it.
const LINKED_SESSION_FORMAT: u32 = 3;
/// Reviews whose result is the plain composition of their inputs.
const REVIEW_FORMAT: u32 = 2;
/// Reviews that combined text edits. Their saved result is replayed, never
/// recombined, so later merge rules cannot change them. Format 2 reviews
/// that combined text are read the same way.
const TEXT_REVIEW_FORMAT: u32 = 3;
/// Change name for `--from` files. Agent names start with a letter or digit,
/// so it never collides with one.
const BORROWED: &str = "~from";
const MAX_NAME: usize = 64;

const USAGE: &str = "\
usage:
  litze start SESSION AGENT...
  litze status [--json] SESSION
  litze advance SESSION NEXT [--after REVIEW]...
  litze try SESSION REVIEW AGENT... [--from REPO SOURCE DEST]...
  litze diff SESSION REVIEW [--edits | --json] [--identity ID]
  litze diff SESSION --agent NAME [--edits | --json]
  litze diff [--edits | --json]        inside an agent or review directory
  litze apply SESSION REVIEW [--identity ID]
  litze recover SESSION REVIEW [--identity ID]";

/// Runs a team command. `args` is the command line without the program name.
///
/// # Errors
///
/// Returns an error with an actionable message for any invalid input,
/// conflict, damaged metadata or failed file operation.
pub fn run(args: &[String]) -> io::Result<()> {
    let mut words: Vec<&str> = args.iter().map(String::as_str).collect();
    // An agent only knows its own directory, so find the session from there.
    let here;
    if let ["diff"] | ["diff", "--edits" | "--json"] = words.as_slice() {
        here = diff::locate(&std::env::current_dir()?)?;
        words.splice(1..1, here.iter().map(String::as_str));
    }
    // Serialize writers with readers to keep a scan from seeing half a review.
    let _guard = match words.as_slice() {
        ["status", "--json"] => return Err(invalid(USAGE)),
        ["status", "--json", path] | ["status" | "diff" | "advance", path, ..] => {
            Some(lock(Path::new(path), false)?)
        }
        ["apply" | "recover" | "try", path, ..] => Some(lock(Path::new(path), true)?),
        _ => None,
    };
    match words.as_slice() {
        ["start", session, agents @ ..] if !agents.is_empty() => start(Path::new(session), agents),
        ["advance", session, next, rest @ ..] => {
            let after = rest
                .chunks(2)
                .map(|pair| match pair {
                    ["--after", name] => Ok(*name),
                    _ => Err(invalid(USAGE)),
                })
                .collect::<io::Result<Vec<_>>>()?;
            advance::run(Path::new(session), Path::new(next), &after)
        }
        ["status", session] => status::run(Path::new(session), false),
        ["status", "--json", session] => status::run(Path::new(session), true),
        ["try", session, review, rest @ ..] => try_review(Path::new(session), review, rest),
        ["diff", session, args @ ..] => diff::run(Path::new(session), args),
        [action @ ("apply" | "recover"), session, review] => {
            apply_review(Path::new(session), review, None, *action == "recover")
        }
        [
            action @ ("apply" | "recover"),
            session,
            review,
            "--identity",
            id,
        ] => apply_review(Path::new(session), review, Some(id), *action == "recover"),
        _ => Err(invalid(format!(
            "unknown or incomplete team command: {}\n{USAGE}",
            words.join(" ")
        ))),
    }
}

// ---------------------------------------------------------------------------
// Commands

#[cfg(unix)]
fn lock(dir: &Path, exclusive: bool) -> io::Result<nix::fcntl::Flock<fs::File>> {
    use nix::fcntl::{Flock, FlockArg, OFlag};
    use std::os::unix::fs::OpenOptionsExt as _;
    let handle = fs::OpenOptions::new()
        .read(true)
        .custom_flags(OFlag::O_DIRECTORY.bits())
        .open(dir)
        .map_err(|err| annotate(&err, &dir.display().to_string()))?;
    let mode = if exclusive {
        FlockArg::LockExclusiveNonblock
    } else {
        FlockArg::LockSharedNonblock
    };
    Flock::lock(handle, mode).map_err(|(_, errno)| {
        let error = io::Error::from(errno);
        annotate(
            &error,
            &format!(
                "cannot lock {}, retry when other Litze commands finish",
                dir.display()
            ),
        )
    })
}

#[cfg(not(unix))]
fn lock(_dir: &Path, _exclusive: bool) -> io::Result<fs::File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "agent sessions currently require Linux or macOS",
    ))
}

fn require_idle(session: &Session) -> io::Result<()> {
    if let Some((review, _)) = apply::pending_review(&session.meta())? {
        return Err(invalid(format!(
            "finish the interrupted apply first with litze recover {} {review}",
            session.root.display()
        )));
    }
    Ok(())
}

fn start(session: &Path, agents: &[&str]) -> io::Result<()> {
    let root = session_root(session)?;
    check_agents(agents)?;
    let cwd = std::env::current_dir()?;
    let commit = files::head(&cwd)?;
    let repo = cwd.canonicalize()?;
    let name = root
        .file_name()
        .ok_or_else(|| invalid("the session path needs a final name"))?;
    let parent = root
        .parent()
        .ok_or_else(|| invalid("the session path needs a parent directory"))?;
    let parent = parent
        .canonicalize()
        .map_err(|err| annotate(&err, &format!("session parent {}", parent.display())))?;
    if parent.starts_with(&repo) {
        return Err(invalid(format!(
            "create the session outside the repository {}",
            repo.display()
        )));
    }
    let repo_text = repo
        .to_str()
        .ok_or_else(|| invalid("the repository path must be UTF-8"))?
        .to_string();
    let (tree, links) = files::snapshot(&repo, &commit)?;
    check_layout(&tree, &tree, &links)?;

    let root = parent.join(name);
    match create_private_dir(&root) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            return Err(invalid(format!(
                "{} already exists; choose a new session path",
                root.display()
            )));
        }
        Err(err) => return Err(annotate(&err, &root.display().to_string())),
    }
    if let Err(err) = lock(&root, true)
        .and_then(|_guard| populate(&root, repo_text, &commit, &tree, &links, agents))
    {
        // The directory was created above, so everything in it is ours.
        fs::remove_dir_all(&root).ok();
        return Err(err);
    }
    println!(
        "started session {} at commit {commit} with {} file(s)",
        root.display(),
        tree.len()
    );
    for agent in agents {
        println!("agent {agent}: {}", root.join(agent).display());
    }
    println!("reviews: {}", root.join(REVIEWS).display());
    print_advice(&root, &tree);
    Ok(())
}

/// What to tell the agents, and how to let mise read its files in the copies.
fn print_advice(root: &Path, tree: &Tree) {
    println!(
        "Tell each agent to edit only its own directory. There is no Git repository in it, so nothing to commit. `litze diff` there shows the agent its own changes."
    );
    let mise = |path: &&String| {
        let name = path.rsplit('/').next().unwrap_or(path);
        matches!(name, "mise.toml" | ".mise.toml") || path.ends_with("mise/config.toml")
    };
    if let Some(path) = tree.keys().find(mise) {
        println!(
            "This project has a {path}. mise ignores or refuses it in a new directory until you trust it. If you trust this project, cover the whole session with:\n  mise settings add trusted_config_paths {}",
            shell_quote(&root.display().to_string())
        );
    }
}

/// `text` as one word for a POSIX shell.
fn shell_quote(text: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "/._-+@%:,=".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn populate(
    root: &Path,
    repo: String,
    commit: &str,
    tree: &Tree,
    links: &Links,
    agents: &[&str],
) -> io::Result<()> {
    for agent in agents {
        files::materialize(&root.join(agent), tree, links)?;
    }
    save_base(root, repo, commit, tree, links, agents)
}

/// Publish the session manifest last so an interrupted setup is never
/// mistaken for a usable session with partially copied agent drafts.
fn save_base(
    root: &Path,
    repo: String,
    commit: &str,
    tree: &Tree,
    links: &Links,
    agents: &[&str],
) -> io::Result<()> {
    let meta = root.join(META);
    create_private_dir(&meta)?;
    fs::create_dir(meta.join(BLOBS))?;
    fs::create_dir(meta.join(REVIEWS))?;
    // This directory is new and private. The base is a disposable copy
    // of a Git commit, so write each distinct blob once. Only saved drafts
    // need the per-blob sync in Store::put. All reads still verify the ID.
    let mut written = BTreeSet::new();
    let mut base = BTreeMap::new();
    for (path, file) in tree {
        let blob = BlobId::of(&file.bytes);
        if written.insert(blob) {
            fs::File::create_new(meta.join(BLOBS).join(blob.to_string()))?
                .write_all(&file.bytes)?;
        }
        let entry = BaseEntry {
            blob,
            executable: file.executable,
        };
        base.insert(path.clone(), entry);
    }
    let mut record = SessionRecord {
        format: session_format(links),
        repo,
        commit: commit.to_string(),
        base_tree: snapshot_of(tree).tree_id(),
        agents: agents.iter().map(|agent| String::from(*agent)).collect(),
        base,
        links: links.clone(),
        identity: Digest::UNSET,
    };
    record.identity = identity::session(&record);
    fs::create_dir(root.join(REVIEWS))?;
    write_new_json(&meta.join(SESSION_FILE), &record)
}

fn try_review(session: &Path, review: &str, rest: &[&str]) -> io::Result<()> {
    check_name("review", review)?;
    let (agents, borrows) = parse_selection(rest)?;
    let session = Session::open(session)?;
    require_idle(&session)?;
    for agent in &agents {
        if !session.record.agents.iter().any(|known| known == agent) {
            return Err(invalid(format!(
                "agent {agent} is not part of this session; it has {}",
                session.record.agents.join(", ")
            )));
        }
    }
    let copy = session.root.join(REVIEWS).join(review);
    let record_dir = session.meta().join(REVIEWS).join(review);
    if exists(&copy) || exists(&record_dir) {
        return Err(invalid(format!(
            "review {review} already exists; reviews are never replaced, so choose a new name"
        )));
    }
    let (base, snapshot) = session.base()?;

    let mut inputs = Inputs::default();
    for agent in &agents {
        let context = format!("agent {agent}");
        let current = files::scan(&session.root.join(agent), &base, &session.record.links)
            .map_err(|err| annotate(&err, &context))?;
        let edits = agent_edits(&base, &current).map_err(|err| annotate(&err, &context))?;
        inputs.agents.push((String::from(*agent), edits));
    }
    let mut dests = BTreeSet::new();
    for (repo, source, dest) in borrows {
        files::validate(dest)?;
        if base.contains_key(dest) {
            return Err(invalid(format!(
                "--from destination {dest} already exists in the base; --from only adds new files"
            )));
        }
        if !dests.insert(dest) {
            return Err(invalid(format!("--from names destination {dest} twice")));
        }
        let repo_path = Path::new(repo);
        let (commit, file) = files::borrow(repo_path, source)
            .map_err(|err| annotate(&err, &format!("--from {repo} {source}")))?;
        let repo = repo_path
            .canonicalize()
            .map_or_else(|_| repo.to_string(), |path| path.display().to_string());
        inputs.borrowed.push(Borrowed {
            repo,
            commit,
            source: source.to_string(),
            dest: dest.to_string(),
            file,
        });
    }

    let composed = compose_inputs(&base, &snapshot, &inputs)?;
    let saved = save_review(&session, review, &base, &inputs, &composed)?;

    println!("review {review}");
    println!("review identity {}", saved.identity);
    println!("candidate {}", composed.candidate);
    for (name, revision) in &composed.revisions {
        println!("agent {name} revision {revision}");
    }
    for item in &inputs.borrowed {
        println!(
            "from {}:{} at {} as {}",
            item.repo, item.source, item.commit, item.dest
        );
    }
    for path in saved.combined_paths() {
        println!("combined text edits in {path}");
        let drafts: Vec<places::Draft<'_>> = inputs
            .agents
            .iter()
            .filter_map(|(name, edits)| {
                let file = edits.get(path)?.as_ref()?;
                Some((name.as_str(), file.bytes.as_slice()))
            })
            .collect();
        let old = base.get(path).map_or(&[][..], |file| file.bytes.as_slice());
        for line in places::settled(old, &drafts) {
            println!("  {line}");
        }
    }
    println!("{} changed path(s):", composed.result.len());
    print_edits(&base, &composed.result);
    println!("directory {}", copy.display());
    println!(
        "Nothing was run. Test in that directory, then inspect with `litze diff` and apply with `litze apply` from the repository."
    );
    Ok(())
}

/// Splits `AGENT... [--from REPO SOURCE DEST]...` into sorted agents and
/// borrowed files.
#[allow(clippy::type_complexity)]
fn parse_selection<'a>(
    words: &[&'a str],
) -> io::Result<(Vec<&'a str>, Vec<(&'a str, &'a str, &'a str)>)> {
    let mut agents = Vec::new();
    let mut borrows = Vec::new();
    let mut seen = BTreeSet::new();
    let mut words = words.iter().copied();
    while let Some(word) = words.next() {
        if word == "--from" {
            match (words.next(), words.next(), words.next()) {
                (Some(repo), Some(source), Some(dest)) => borrows.push((repo, source, dest)),
                _ => return Err(invalid("--from needs REPO SOURCE DEST")),
            }
        } else if word.starts_with('-') {
            return Err(invalid(format!("unknown option {word}\n{USAGE}")));
        } else {
            if !seen.insert(word) {
                return Err(invalid(format!("agent {word} is selected twice")));
            }
            agents.push(word);
        }
    }
    if agents.is_empty() {
        return Err(invalid(format!("select at least one agent\n{USAGE}")));
    }
    agents.sort_unstable();
    Ok((agents, borrows))
}

fn save_review(
    session: &Session,
    review: &str,
    base: &Tree,
    inputs: &Inputs,
    composed: &Composed,
) -> io::Result<ReviewRecord> {
    let links = &session.record.links;
    let tree = checked_tree(base, &composed.result, links)?;
    let records = session.meta().join(REVIEWS);
    fs::create_dir_all(&records)?;
    let record_dir = records.join(review);
    // The session lock serializes publishers. A killed writer can leave
    // scratch data, but readers only discover fully materialized reviews.
    let copies = session.root.join(REVIEWS);
    fs::create_dir_all(&copies)?;
    let copy = copies.join(review);
    if record_dir.try_exists()? || copy.try_exists()? {
        return Err(invalid(format!(
            "review {review} already exists; choose a new name"
        )));
    }
    let stage = tempfile::Builder::new()
        .prefix(".saving-")
        .tempdir_in(session.meta())?;
    let record = review_record(session, review, inputs, composed)?;
    let metadata = stage.path().join("metadata");
    fs::create_dir(&metadata)?;
    write_new_json(&metadata.join(REVIEW_FILE), &record)?;
    let draft = stage.path().join("copy");
    files::materialize(&draft, &tree, links)?;
    fs::rename(draft, &copy)?;
    if let Err(err) = fs::rename(metadata, record_dir) {
        let _ = fs::rename(&copy, stage.path().join("copy"));
        return Err(err);
    }
    Ok(record)
}

fn review_record(
    session: &Session,
    review: &str,
    inputs: &Inputs,
    composed: &Composed,
) -> io::Result<ReviewRecord> {
    let mut agents = Vec::new();
    for ((name, edits), (_, revision)) in inputs.agents.iter().zip(&composed.revisions) {
        agents.push(AgentRecord {
            name: name.clone(),
            revision: *revision,
            edits: session.store.put_edits(edits)?,
        });
    }
    let mut borrowed = Vec::new();
    for item in &inputs.borrowed {
        borrowed.push(BorrowRecord {
            repo: item.repo.clone(),
            commit: item.commit.clone(),
            source: item.source.clone(),
            dest: item.dest.clone(),
            blob: session.store.put(&item.file.bytes)?,
            executable: item.file.executable,
        });
    }
    let mut record = ReviewRecord {
        format: REVIEW_FORMAT,
        session: session.record.identity,
        review: review.to_string(),
        commit: session.record.commit.clone(),
        base_tree: session.record.base_tree,
        candidate: composed.candidate,
        agents,
        borrowed,
        result: session.store.put_edits(&composed.result)?,
        identity: Digest::UNSET,
    };
    if !record.combined_paths().is_empty() {
        record.format = TEXT_REVIEW_FORMAT;
    }
    record.identity = identity::review(&record);
    Ok(record)
}

fn verify_identity(frozen: &Frozen, expected: Option<&str>) -> io::Result<()> {
    if expected.is_some_and(|id| id != frozen.record.identity.to_string()) {
        return Err(invalid(
            "review identity changed; inspect the saved review and confirm again",
        ));
    }
    Ok(())
}

fn apply_review(
    session: &Path,
    review: &str,
    expected: Option<&str>,
    recover: bool,
) -> io::Result<()> {
    let repo = std::env::current_dir()?;
    let _checkout = lock(&repo, true)?;
    let commit = files::head(&repo)?;
    let session = Session::open(session)?;
    if repo.canonicalize()? != Path::new(&session.record.repo) {
        return Err(invalid(format!(
            "run apply from the repository this session started in: {}",
            session.record.repo
        )));
    }
    if commit != session.record.commit {
        return Err(invalid(format!(
            "HEAD is {commit}, but the session started at {}; check out that commit or use litze advance to continue in a new session",
            session.record.commit
        )));
    }
    let (base, snapshot) = session.base()?;
    let frozen = load_review(&session, &base, &snapshot, review)?;
    verify_identity(&frozen, expected)?;
    if !recover {
        check_review_copy(&session, review, &base, &frozen)?;
    }
    let (old, new) = affected(&base, &frozen.result);
    apply::apply_review(
        &repo,
        &commit,
        &old,
        &new,
        &session.meta(),
        review,
        &frozen.record.identity.to_string(),
        recover,
    )?;
    if frozen.result.is_empty() {
        println!("review {review} changes nothing; nothing to apply");
        return Ok(());
    }

    println!(
        "applied review {review} (identity {}, candidate {}) to {}",
        frozen.record.identity.short(),
        frozen.candidate,
        repo.display()
    );
    print_edits(&base, &frozen.result);
    println!("Nothing was staged or committed.");
    Ok(())
}

/// Refuses to apply when someone edited the reviewed files in the disposable
/// copy: those edits would silently be lost. New files, such as test
/// artifacts, are fine. A missing copy is fine too. The saved record
/// supplies the bytes for the patch.
fn check_review_copy(
    session: &Session,
    review: &str,
    base: &Tree,
    frozen: &Frozen,
) -> io::Result<()> {
    let copy = session.root.join(REVIEWS).join(review);
    match fs::symlink_metadata(&copy) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(annotate(&err, &copy.display().to_string())),
        Ok(meta) if !meta.is_dir() => {
            return Err(invalid(format!(
                "{} is not a directory; remove it and apply again",
                copy.display()
            )));
        }
        Ok(_) => {}
    }
    // A build can create a large output tree. Only inspect the paths the
    // reviewer was given, including files the review was meant to delete.
    let links = &session.record.links;
    let mut changed = links::changed(&copy, links)?;
    let tree = checked_tree(base, &frozen.result, links)?;
    for (path, file) in &tree {
        if files::read_tracked(&copy, path, file.executable)?.as_ref() != Some(file) {
            changed.push(path.as_str());
        }
    }
    for (path, edit) in &frozen.result {
        if edit.is_none() && files::read_tracked(&copy, path, false)?.is_some() {
            changed.push(path.as_str());
        }
    }
    if changed.is_empty() {
        return Ok(());
    }
    Err(invalid(format!(
        "the review copy {} changes reviewed files: {}. Edits there are never applied. Make them in an agent workspace and run try with a new review name, or restore the files",
        copy.display(),
        changed.join(", ")
    )))
}

// ---------------------------------------------------------------------------
// Composition

#[derive(Default)]
struct Inputs {
    /// Selected agents, sorted by name, with their edits against the base.
    agents: Vec<(String, Edits)>,
    borrowed: Vec<Borrowed>,
}

struct Borrowed {
    repo: String,
    commit: String,
    source: String,
    dest: String,
    file: File,
}

struct Composed {
    candidate: CandidateId,
    /// Each agent's revision, in input order.
    revisions: Vec<(String, RevisionId)>,
    result: Edits,
}

/// Composes the inputs with Litze. Conflicts are errors: nothing is chosen.
fn compose_inputs(base: &Tree, snapshot: &Snapshot, inputs: &Inputs) -> io::Result<Composed> {
    let (changes, revisions, borrowed) = changes_of(snapshot, inputs)?;
    let candidate = match compose_text(snapshot, &changes) {
        Ok(candidate) => candidate,
        Err(ComposeError::Conflicts(conflicts)) => return Err(conflict_error(base, &conflicts)),
        Err(err) => return Err(invalid(format!("cannot compose: {err}"))),
    };
    finish_composed(&candidate, base, inputs, revisions, &borrowed)
}

/// Rebuilds a saved review's candidate from its inputs without combining
/// text again: each combined file takes its merged bytes from the saved
/// result, read through the verifying store. Succeeds only when the
/// rebuilt candidate is the recorded one, which binds every input and
/// every merged content.
fn replay_inputs(
    base: &Tree,
    snapshot: &Snapshot,
    inputs: &Inputs,
    record: &ReviewRecord,
    store: &Store,
) -> io::Result<Composed> {
    let (changes, revisions, borrowed) = changes_of(snapshot, inputs)?;
    let mut failure = None;
    let candidate = replay_text(snapshot, &changes, record.candidate, |path| {
        match record.result.get(path) {
            Some(EditRecord::Write { blob, .. }) => match store.get(blob) {
                Ok(bytes) => Some(bytes),
                Err(err) => {
                    failure.get_or_insert(err);
                    None
                }
            },
            _ => None,
        }
    });
    if let Some(err) = failure {
        return Err(err);
    }
    let candidate =
        candidate.ok_or_else(|| invalid("the rebuilt candidate differs from the recorded one"))?;
    finish_composed(&candidate, base, inputs, revisions, &borrowed)
}

/// Each input as a Litze change sorted by name, each agent's revision in
/// input order and the `--from` edits.
#[allow(clippy::type_complexity)]
fn changes_of(
    snapshot: &Snapshot,
    inputs: &Inputs,
) -> io::Result<(Vec<Change>, Vec<(String, RevisionId)>, Edits)> {
    let mut changes = Vec::new();
    let mut revisions = Vec::new();
    for (name, edits) in &inputs.agents {
        let change = change_of(snapshot, name, edits)?;
        revisions.push((name.clone(), change.revision_id()));
        changes.push(change);
    }
    let borrowed: Edits = inputs
        .borrowed
        .iter()
        .map(|item| (item.dest.clone(), Some(item.file.clone())))
        .collect();
    if !borrowed.is_empty() {
        changes.push(change_of(snapshot, BORROWED, &borrowed)?);
    }
    changes.sort_by(|a, b| a.name().cmp(b.name()));
    Ok((changes, revisions, borrowed))
}

fn finish_composed(
    candidate: &Candidate,
    base: &Tree,
    inputs: &Inputs,
    revisions: Vec<(String, RevisionId)>,
    borrowed: &Edits,
) -> io::Result<Composed> {
    let mut sources: Vec<&Edits> = inputs.agents.iter().map(|(_, edits)| edits).collect();
    sources.push(borrowed);
    let result = result_edits(candidate, base, &sources)?;
    Ok(Composed {
        candidate: candidate.id(),
        revisions,
        result,
    })
}

fn conflict_error(base: &Tree, conflicts: &[Conflict]) -> io::Error {
    let mut message = String::from(
        "the selected work conflicts, so no review was created. Litze never picks a side:",
    );
    for conflict in conflicts {
        let mut names: Vec<&str> = conflict
            .sides
            .iter()
            .map(|(name, _)| {
                if name == BORROWED {
                    "--from"
                } else {
                    name.as_str()
                }
            })
            .collect();
        names.dedup();
        let line = format!(
            "\n  {} on {}: {}",
            conflict.kind,
            conflict.path,
            names.join(", ")
        );
        message.push_str(&line);
        if conflict.kind != ConflictKind::EditEdit {
            continue;
        }
        let drafts: Vec<places::Draft<'_>> = conflict
            .sides
            .iter()
            .filter_map(|(name, edit)| match edit {
                Edit::Write(blob) => Some((name.as_str(), blob.as_ref())),
                Edit::Delete => None,
            })
            .collect();
        let old = base
            .get(&conflict.path)
            .map_or(&[][..], |file| file.bytes.as_slice());
        for place in places::conflicts(old, &drafts) {
            message.push_str("\n    ");
            message.push_str(&place);
        }
    }
    message.push_str(
        "\nInspect a draft with `litze diff SESSION --agent NAME --edits`. To settle a place, give both drafts the same text there. If both only add lines, it's enough to copy one draft's lines into the other, right before the lines it added itself. You can also leave an agent out. Then run try again.",
    );
    invalid(message)
}

fn change_of(snapshot: &Snapshot, name: &str, edits: &Edits) -> io::Result<Change> {
    let mut workspace = snapshot.fork(name);
    for (path, edit) in edits {
        match edit {
            Some(file) => workspace.write(path, &file.bytes),
            None => workspace
                .delete(path)
                .map_err(|err| invalid(format!("{name}: {err}")))?,
        }
    }
    Ok(workspace.change())
}

/// The edits that turn `base` into `current`. Changing the executable bit of
/// a tracked file is refused.
fn agent_edits(base: &Tree, current: &Tree) -> io::Result<Edits> {
    let mut edits = Edits::new();
    for path in base.keys() {
        if !current.contains_key(path) {
            edits.insert(path.clone(), None);
        }
    }
    for (path, file) in current {
        files::validate(path)?;
        match base.get(path) {
            Some(old) if old == file => {}
            Some(old) if old.executable != file.executable => {
                return Err(invalid(format!(
                    "{path}: changing the executable bit is not supported; restore its mode"
                )));
            }
            _ => {
                edits.insert(path.clone(), Some(file.clone()));
            }
        }
    }
    Ok(edits)
}

/// The candidate's effective edits with file modes. A tracked file keeps its
/// mode; a new file takes the mode of every input that adds it, which must agree.
fn result_edits(candidate: &Candidate, base: &Tree, sources: &[&Edits]) -> io::Result<Edits> {
    let mut result = Edits::new();
    for (path, edit) in candidate.edits() {
        match edit {
            Edit::Delete => {
                if base.contains_key(path) {
                    result.insert(path.to_string(), None);
                }
            }
            Edit::Write(blob) => {
                let bytes: &[u8] = blob;
                let executable = match base.get(path) {
                    Some(old) if old.bytes == bytes => continue,
                    Some(old) => old.executable,
                    None => new_mode(path, bytes, sources)?,
                };
                let file = File {
                    bytes: bytes.to_vec(),
                    executable,
                };
                result.insert(path.to_string(), Some(file));
            }
        }
    }
    Ok(result)
}

fn new_mode(path: &str, bytes: &[u8], sources: &[&Edits]) -> io::Result<bool> {
    let modes: BTreeSet<bool> = sources
        .iter()
        .filter_map(|edits| match edits.get(path) {
            Some(Some(file)) if file.bytes == bytes => Some(file.executable),
            _ => None,
        })
        .collect();
    let mut modes = modes.into_iter();
    match (modes.next(), modes.next()) {
        (Some(mode), None) => Ok(mode),
        (Some(_), Some(_)) => Err(invalid(format!(
            "{path} is added with the same content but different executable bits; make the workspaces agree"
        ))),
        (None, _) => Err(io::Error::other(format!(
            "no selected input adds {path}; cannot tell its mode"
        ))),
    }
}

/// Only the commands that create or check a review directory need all
/// files. Keep status and diff proportional to the saved edits after
/// loading the shared base.
fn checked_tree(base: &Tree, edits: &Edits, links: &Links) -> io::Result<Tree> {
    let tree = apply_edits(base, edits);
    check_layout(base, &tree, links)?;
    Ok(tree)
}

fn apply_edits(base: &Tree, edits: &Edits) -> Tree {
    let mut tree = base.clone();
    for (path, edit) in edits {
        match edit {
            Some(file) => {
                tree.insert(path.clone(), file.clone());
            }
            None => {
                tree.remove(path);
            }
        }
    }
    tree
}

/// Every path must be valid, no file may sit where another path needs a
/// directory, no file may replace or sit below a symlink, and no new spelling
/// may differ from another only in case.
fn check_layout(base: &Tree, tree: &Tree, links: &Links) -> io::Result<()> {
    let mut known: BTreeSet<&str> = BTreeSet::new();
    for path in base.keys().chain(links.keys()) {
        known.extend(prefixes(path));
    }
    let mut spellings: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    // Include old spellings and parent directories even for deleted files.
    // A review must be applicable on a case-insensitive checkout too.
    for prefix in &known {
        spellings
            .entry(prefix.to_lowercase())
            .or_default()
            .insert(prefix);
    }
    for path in tree.keys() {
        files::validate(path)?;
        if let Some(link) = prefixes(path).find(|prefix| links.contains_key(*prefix)) {
            return Err(invalid(format!(
                "{path} would replace or sit below the tracked symlink {link}"
            )));
        }
        if !base.contains_key(path) && known.contains(path.as_str()) {
            return Err(invalid(format!(
                "{path} changes from a directory to a file"
            )));
        }
        for prefix in prefixes(path) {
            if prefix.len() < path.len() && (tree.contains_key(prefix) || base.contains_key(prefix))
            {
                return Err(invalid(format!(
                    "{prefix} would be both a file and the directory holding {path}"
                )));
            }
            spellings
                .entry(prefix.to_lowercase())
                .or_default()
                .insert(prefix);
        }
    }
    for names in spellings.values() {
        if names.len() > 1 && names.iter().any(|name| !known.contains(name)) {
            let names: Vec<&str> = names.iter().copied().collect();
            return Err(invalid(format!(
                "paths {} differ only in case and collide on case-insensitive file systems",
                names.join(", ")
            )));
        }
    }
    Ok(())
}

/// Each ancestor directory of `path`, then `path` itself.
fn prefixes(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/')
        .filter_map(move |(index, _)| path.get(..index))
        .chain(std::iter::once(path))
}

fn affected(base: &Tree, result: &Edits) -> (Tree, Tree) {
    let mut old = Tree::new();
    let mut new = Tree::new();
    for (path, edit) in result {
        if let Some(file) = base.get(path) {
            old.insert(path.clone(), file.clone());
        }
        if let Some(file) = edit {
            new.insert(path.clone(), file.clone());
        }
    }
    (old, new)
}

fn kind(base: &Tree, path: &str, edit: Option<&File>) -> &'static str {
    match (base.contains_key(path), edit) {
        (_, None) => "deleted",
        (true, Some(_)) => "modified",
        (false, Some(_)) => "added",
    }
}

fn print_edits(base: &Tree, edits: &Edits) {
    for (path, edit) in edits {
        println!("  {} {path}", kind(base, path, edit.as_ref()));
    }
}

fn snapshot_of(tree: &Tree) -> Snapshot {
    Snapshot::new(
        tree.iter()
            .map(|(path, file)| (path.as_str(), file.bytes.as_slice())),
    )
}

// ---------------------------------------------------------------------------
// Stored state

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionRecord {
    format: u32,
    /// Canonical path of the original repository.
    repo: String,
    commit: String,
    base_tree: TreeId,
    agents: Vec<String>,
    base: BTreeMap<String, BaseEntry>,
    /// Symlinks at the base, which no agent may change.
    #[serde(default, skip_serializing_if = "Links::is_empty")]
    links: Links,
    /// CLI identity of every field above, including executable bits.
    identity: Digest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BaseEntry {
    blob: BlobId,
    executable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum EditRecord {
    Write { blob: BlobId, executable: bool },
    Delete,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewRecord {
    format: u32,
    /// Identity of the session this review was frozen in.
    session: Digest,
    review: String,
    commit: String,
    base_tree: TreeId,
    candidate: CandidateId,
    /// Sorted by name.
    agents: Vec<AgentRecord>,
    borrowed: Vec<BorrowRecord>,
    result: BTreeMap<String, EditRecord>,
    /// CLI identity of every field above, including modes and provenance.
    identity: Digest,
}

impl ReviewRecord {
    /// A clean whole-file composition preserves each input edit exactly.
    /// A difference means at least two drafts contributed distinct text.
    /// Derive this from verified records so later drafts cannot change it.
    fn combined_paths(&self) -> BTreeSet<&str> {
        if self.agents.len() < 2 {
            return BTreeSet::new();
        }
        self.agents
            .iter()
            .flat_map(|agent| &agent.edits)
            .filter_map(|(path, edit)| {
                (self.result.get(path) != Some(edit)).then_some(path.as_str())
            })
            .collect()
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentRecord {
    name: String,
    revision: RevisionId,
    edits: BTreeMap<String, EditRecord>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BorrowRecord {
    /// Provenance only: never read again after `try`.
    repo: String,
    commit: String,
    source: String,
    dest: String,
    blob: BlobId,
    executable: bool,
}

struct Session {
    root: PathBuf,
    record: SessionRecord,
    store: Store,
}

impl Session {
    fn open(session: &Path) -> io::Result<Self> {
        let root = session.canonicalize().map_err(|err| {
            invalid(format!(
                "{} is not a litze session: {err}",
                session.display()
            ))
        })?;
        let meta = root.join(META);
        let file = meta.join(SESSION_FILE);
        if !file.is_file() {
            return Err(invalid(format!(
                "{} is not a litze session: {} is missing",
                root.display(),
                file.display()
            )));
        }
        let record: SessionRecord = read_json(&file)?;
        if record.format != session_format(&record.links) {
            return Err(corrupt(
                &file,
                format!(
                    "format {} is not supported here, only {SESSION_FORMAT}, or {LINKED_SESSION_FORMAT} with symlinks",
                    record.format
                ),
            ));
        }
        if identity::session(&record) != record.identity {
            return Err(corrupt(&file, "its identity does not match its contents"));
        }
        if std::env::var_os("LITZE_SESSION_ID")
            .is_some_and(|id| id != std::ffi::OsStr::new(&record.identity.to_string()))
        {
            return Err(invalid(
                "the session was replaced; reopen it before continuing",
            ));
        }
        check_commit(&record.commit).map_err(|err| corrupt(&file, err))?;
        if record.agents.is_empty() {
            return Err(corrupt(&file, "it lists no agents"));
        }
        check_agents(&record.agents).map_err(|err| corrupt(&file, err))?;
        for path in record.base.keys() {
            files::validate(path).map_err(|err| corrupt(&file, err))?;
        }
        links::check(&record.links).map_err(|err| corrupt(&file, err))?;
        Ok(Self {
            root,
            record,
            store: Store {
                dir: meta.join(BLOBS),
            },
        })
    }

    fn meta(&self) -> PathBuf {
        self.root.join(META)
    }

    /// The verified base tree and its snapshot.
    fn base(&self) -> io::Result<(Tree, Snapshot)> {
        let mut tree = Tree::new();
        for (path, entry) in &self.record.base {
            let file = File {
                bytes: self.store.get(&entry.blob)?,
                executable: entry.executable,
            };
            tree.insert(path.clone(), file);
        }
        let snapshot = snapshot_of(&tree);
        if snapshot.tree_id() != self.record.base_tree {
            return Err(corrupt(
                &self.meta().join(SESSION_FILE),
                "the base files do not match the recorded tree",
            ));
        }
        Ok((tree, snapshot))
    }

    fn load_edits(&self, records: &BTreeMap<String, EditRecord>) -> io::Result<Edits> {
        let mut edits = Edits::new();
        for (path, record) in records {
            files::validate(path)?;
            let edit = match record {
                EditRecord::Write { blob, executable } => Some(File {
                    bytes: self.store.get(blob)?,
                    executable: *executable,
                }),
                EditRecord::Delete => None,
            };
            edits.insert(path.clone(), edit);
        }
        Ok(edits)
    }
}

/// A frozen review, rebuilt and verified from its records.
struct Frozen {
    record: ReviewRecord,
    candidate: CandidateId,
    result: Edits,
}

/// A stored delta must contain only real changes a workspace scan could
/// have produced. Verify just those paths, without cloning the base per agent.
fn valid_delta(base: &Tree, edits: &Edits) -> bool {
    edits
        .iter()
        .all(|(path, edit)| match (base.get(path), edit) {
            (None, None) => false,
            (Some(old), Some(new)) => old.executable == new.executable && old.bytes != new.bytes,
            _ => true,
        })
}

fn load_review(
    session: &Session,
    base: &Tree,
    snapshot: &Snapshot,
    review: &str,
) -> io::Result<Frozen> {
    check_name("review", review)?;
    let file = session.meta().join(REVIEWS).join(review).join(REVIEW_FILE);
    if !file.is_file() {
        return Err(invalid(format!(
            "review {review} does not exist in {}; run status to list reviews",
            session.root.display()
        )));
    }
    let record: ReviewRecord = read_json(&file)?;
    let bad = |message: String| corrupt(&file, message);
    if record.format != REVIEW_FORMAT && record.format != TEXT_REVIEW_FORMAT {
        return Err(bad(format!(
            "format {} is not supported, only {REVIEW_FORMAT} and {TEXT_REVIEW_FORMAT}",
            record.format
        )));
    }
    if identity::review(&record) != record.identity {
        return Err(bad("its identity does not match its contents".into()));
    }
    if record.format == TEXT_REVIEW_FORMAT && record.combined_paths().is_empty() {
        return Err(bad(format!(
            "format {TEXT_REVIEW_FORMAT} needs combined text edits"
        )));
    }
    if record.session != session.record.identity
        || record.review != review
        || record.commit != session.record.commit
        || record.base_tree != session.record.base_tree
    {
        return Err(bad("it does not belong to this session".into()));
    }
    let names: Vec<&str> = record.agents.iter().map(|a| a.name.as_str()).collect();
    if names.is_empty() || !names.iter().zip(names.iter().skip(1)).all(|(a, b)| a < b) {
        return Err(bad("its agents must be sorted, unique and not empty".into()));
    }
    let mut inputs = Inputs::default();
    for agent in &record.agents {
        if !session.record.agents.contains(&agent.name) {
            return Err(bad(format!(
                "agent {} is not part of the session",
                agent.name
            )));
        }
        let edits = session.load_edits(&agent.edits)?;
        if !valid_delta(base, &edits) {
            return Err(bad(format!("agent {} has inconsistent edits", agent.name)));
        }
        inputs.agents.push((agent.name.clone(), edits));
    }
    let mut dests = BTreeSet::new();
    for item in &record.borrowed {
        files::validate(&item.dest).map_err(|err| bad(err.to_string()))?;
        files::validate(&item.source).map_err(|err| bad(err.to_string()))?;
        check_commit(&item.commit).map_err(|err| bad(err.to_string()))?;
        if base.contains_key(&item.dest) || !dests.insert(item.dest.as_str()) {
            return Err(bad(format!("--from destination {} is invalid", item.dest)));
        }
        inputs.borrowed.push(Borrowed {
            repo: item.repo.clone(),
            commit: item.commit.clone(),
            source: item.source.clone(),
            dest: item.dest.clone(),
            file: File {
                bytes: session.store.get(&item.blob)?,
                executable: item.executable,
            },
        });
    }
    let composed = replay_inputs(base, snapshot, &inputs, &record, &session.store)
        .map_err(|err| bad(format!("its inputs no longer compose: {err}")))?;
    let revisions_match = composed
        .revisions
        .iter()
        .zip(&record.agents)
        .all(|((_, revision), agent)| *revision == agent.revision);
    if composed.candidate != record.candidate || !revisions_match {
        return Err(bad(
            "the rebuilt candidate differs from the recorded one".into()
        ));
    }
    if record.result != identity::records(&composed.result) {
        return Err(bad(
            "the recorded result differs from the rebuilt candidate".into(),
        ));
    }
    Ok(Frozen {
        record,
        candidate: composed.candidate,
        result: composed.result,
    })
}

/// Content-addressed file bytes, verified on every read.
struct Store {
    dir: PathBuf,
}

impl Store {
    fn get(&self, id: &BlobId) -> io::Result<Vec<u8>> {
        let path = self.dir.join(id.to_string());
        let bytes = fs::read(&path).map_err(|err| corrupt(&path, err))?;
        if BlobId::of(&bytes) != *id {
            return Err(corrupt(&path, "its content does not match its name"));
        }
        Ok(bytes)
    }

    fn put(&self, bytes: &[u8]) -> io::Result<BlobId> {
        let id = BlobId::of(bytes);
        let path = self.dir.join(id.to_string());
        if exists(&path) {
            self.get(&id)?;
            return Ok(id);
        }
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(&path).map_err(|err| err.error)?;
        Ok(id)
    }

    fn put_edits(&self, edits: &Edits) -> io::Result<BTreeMap<String, EditRecord>> {
        let mut records = BTreeMap::new();
        for (path, edit) in edits {
            let record = match edit {
                Some(file) => EditRecord::Write {
                    blob: self.put(&file.bytes)?,
                    executable: file.executable,
                },
                None => EditRecord::Delete,
            };
            records.insert(path.clone(), record);
        }
        Ok(records)
    }
}

// ---------------------------------------------------------------------------
// Small helpers

fn session_format(links: &Links) -> u32 {
    if links.is_empty() {
        SESSION_FORMAT
    } else {
        LINKED_SESSION_FORMAT
    }
}

fn check_name(kind: &str, name: &str) -> io::Result<()> {
    let mut chars = name.chars();
    let starts = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest = chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if starts && rest && name.len() <= MAX_NAME {
        return Ok(());
    }
    Err(invalid(format!(
        "{kind} name {name:?} must start with an ASCII letter or digit and use only letters, digits, '-' and '_' (at most {MAX_NAME})"
    )))
}

fn check_agents<S: AsRef<str>>(agents: &[S]) -> io::Result<()> {
    let mut seen = BTreeSet::new();
    for agent in agents {
        let agent = agent.as_ref();
        check_name("agent", agent)?;
        if agent.eq_ignore_ascii_case(REVIEWS) {
            return Err(invalid(format!(
                "agent name {agent:?} is reserved for review copies"
            )));
        }
        if !seen.insert(agent.to_ascii_lowercase()) {
            return Err(invalid(format!(
                "agent {agent} is named twice; names that differ only in case collide on some file systems"
            )));
        }
    }
    Ok(())
}

fn check_commit(commit: &str) -> io::Result<()> {
    let hex = commit
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if hex && (commit.len() == 40 || commit.len() == 64) {
        Ok(())
    } else {
        Err(invalid(format!("{commit:?} is not a full commit ID")))
    }
}

/// The absolute session path. Its final component must be a valid name.
fn session_root(session: &Path) -> io::Result<PathBuf> {
    let name = session
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid(format!("session {} needs a final name", session.display())))?;
    check_name("session", name)?;
    std::path::absolute(session)
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let bytes = fs::read(path).map_err(|err| annotate(&err, &path.display().to_string()))?;
    serde_json::from_slice(&bytes)
        .map_err(|err| corrupt(path, format!("malformed metadata: {err}")))
}

/// Writes a metadata file that must not exist yet. Records are never replaced.
fn write_new_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    let parent = path
        .parent()
        .ok_or_else(|| invalid("missing metadata directory"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path)
        .map_err(|err| annotate(&err.error, &path.display().to_string()))?;
    Ok(())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn corrupt(path: &Path, message: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "{}: {message}; the session metadata is damaged or from another version",
            path.display()
        ),
    )
}

fn annotate(err: &io::Error, context: &str) -> io::Error {
    io::Error::new(err.kind(), format!("{context}: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str, executable: bool) -> File {
        File {
            bytes: text.as_bytes().to_vec(),
            executable,
        }
    }

    fn tree(entries: &[(&str, &str)]) -> Tree {
        entries
            .iter()
            .map(|(path, text)| ((*path).to_string(), file(text, false)))
            .collect()
    }

    fn edits(entries: &[(&str, Option<File>)]) -> Edits {
        entries
            .iter()
            .map(|(path, edit)| ((*path).to_string(), edit.clone()))
            .collect()
    }

    fn agents(list: Vec<(&str, Edits)>) -> Inputs {
        Inputs {
            agents: list
                .into_iter()
                .map(|(name, edits)| (name.to_string(), edits))
                .collect(),
            borrowed: Vec::new(),
        }
    }

    #[test]
    fn names_are_simple_and_agents_unique() {
        assert!(check_name("agent", "agent-1_b").is_ok());
        for bad in ["", "-a", "_a", "a b", "a/b", ".litze", "ä", &"a".repeat(65)] {
            assert!(check_name("agent", bad).is_err(), "{bad:?}");
        }
        assert!(check_agents(&["a", "b"]).is_ok());
        assert!(check_agents(&["a", "A"]).is_err());
        assert!(check_agents(&["Reviews"]).is_err());
    }

    #[test]
    fn commits_must_be_full_lowercase_hex() {
        assert!(check_commit(&"a".repeat(40)).is_ok());
        assert!(check_commit(&"0".repeat(64)).is_ok());
        assert!(check_commit(&"A".repeat(40)).is_err());
        assert!(check_commit("abc").is_err());
    }

    #[test]
    fn selection_is_sorted_and_rejects_duplicates() -> io::Result<()> {
        let (agents, borrows) = parse_selection(&["b", "a", "--from", "r", "s", "d"])?;
        assert_eq!(agents, ["a", "b"]);
        assert_eq!(borrows, [("r", "s", "d")]);
        assert!(parse_selection(&["a", "a"]).is_err());
        assert!(parse_selection(&["--from", "r", "s", "d"]).is_err());
        assert!(parse_selection(&["a", "--from", "r", "s"]).is_err());
        assert!(parse_selection(&["a", "--force"]).is_err());
        Ok(())
    }

    #[test]
    fn layout_rejects_file_directory_and_case_collisions() {
        let base = tree(&[("src/lib.rs", "x"), ("README", "r")]);
        assert!(check_layout(&base, &base, &Links::new()).is_ok());
        let file_and_dir = tree(&[("src/lib.rs", "x"), ("src", "y")]);
        assert!(check_layout(&base, &file_and_dir, &Links::new()).is_err());
        let nested = tree(&[("README", "r"), ("README/more", "y")]);
        assert!(check_layout(&base, &nested, &Links::new()).is_err());
        let case = tree(&[("README", "r"), ("readme", "y")]);
        assert!(check_layout(&base, &case, &Links::new()).is_err());
        let dir_case = tree(&[("src/lib.rs", "x"), ("SRC/main.rs", "y")]);
        assert!(check_layout(&base, &dir_case, &Links::new()).is_err());
        // A collision already present in the base is left alone.
        let both = tree(&[("README", "r"), ("readme", "y")]);
        assert!(check_layout(&both, &both, &Links::new()).is_ok());
    }

    #[test]
    fn agent_edits_classify_and_reject_mode_changes() -> io::Result<()> {
        let base = tree(&[("keep", "k"), ("edit", "1"), ("gone", "g")]);
        let mut current = tree(&[("keep", "k"), ("edit", "2"), ("new", "n")]);
        let found = agent_edits(&base, &current)?;
        let expected = edits(&[
            ("edit", Some(file("2", false))),
            ("gone", None),
            ("new", Some(file("n", false))),
        ]);
        assert_eq!(found, expected);
        current.insert("keep".into(), file("k", true));
        assert!(agent_edits(&base, &current).is_err());
        Ok(())
    }

    #[test]
    fn disjoint_work_composes_with_modes() -> io::Result<()> {
        let base = tree(&[("a", "1"), ("b", "1")]);
        let snapshot = snapshot_of(&base);
        let inputs = agents(vec![
            ("one", edits(&[("a", Some(file("2", false)))])),
            (
                "two",
                edits(&[("b", None), ("tool", Some(file("#!", true)))]),
            ),
        ]);
        let composed = compose_inputs(&base, &snapshot, &inputs)?;
        let expected = edits(&[
            ("a", Some(file("2", false))),
            ("b", None),
            ("tool", Some(file("#!", true))),
        ]);
        assert_eq!(composed.result, expected);
        assert_eq!(
            checked_tree(&base, &composed.result, &Links::new())?,
            apply_edits(&base, &expected)
        );
        assert_eq!(composed.revisions.len(), 2);
        // The same inputs always give the same candidate.
        assert_eq!(
            compose_inputs(&base, &snapshot, &inputs)?.candidate,
            composed.candidate
        );
        Ok(())
    }

    #[test]
    fn conflicts_are_reported_never_chosen() {
        let base = tree(&[("a", "1")]);
        let snapshot = snapshot_of(&base);
        let inputs = agents(vec![
            ("one", edits(&[("a", Some(file("2", false)))])),
            ("two", edits(&[("a", Some(file("3", false)))])),
        ]);
        let result = compose_inputs(&base, &snapshot, &inputs);
        assert!(matches!(&result, Err(err) if err.to_string().contains("on a: one, two")));
    }

    #[test]
    fn equal_additions_must_agree_on_mode() {
        let base = tree(&[("a", "1")]);
        let snapshot = snapshot_of(&base);
        let inputs = agents(vec![
            ("one", edits(&[("x", Some(file("same", true)))])),
            ("two", edits(&[("x", Some(file("same", false)))])),
        ]);
        let result = compose_inputs(&base, &snapshot, &inputs);
        assert!(matches!(&result, Err(err) if err.to_string().contains("executable")));
    }

    #[test]
    fn new_file_and_directory_from_different_agents_collide() {
        let base = tree(&[("a", "1")]);
        let snapshot = snapshot_of(&base);
        let inputs = agents(vec![
            ("one", edits(&[("x", Some(file("f", false)))])),
            ("two", edits(&[("x/y", Some(file("g", false)))])),
        ]);
        let result = compose_inputs(&base, &snapshot, &inputs)
            .and_then(|composed| checked_tree(&base, &composed.result, &Links::new()));
        assert!(matches!(&result, Err(err) if err.to_string().contains("directory")));
    }

    #[test]
    fn borrowed_files_join_the_candidate() -> io::Result<()> {
        let base = tree(&[("a", "1")]);
        let snapshot = snapshot_of(&base);
        let mut inputs = agents(vec![("one", edits(&[("a", Some(file("2", false)))]))]);
        inputs.borrowed.push(Borrowed {
            repo: "/elsewhere".into(),
            commit: "a".repeat(40),
            source: "lib/x".into(),
            dest: "vendor/x".into(),
            file: file("borrowed", false),
        });
        let composed = compose_inputs(&base, &snapshot, &inputs)?;
        assert_eq!(
            composed.result.get("vendor/x"),
            Some(&Some(file("borrowed", false)))
        );
        assert_eq!(composed.revisions.len(), 1);
        Ok(())
    }

    #[test]
    fn stored_delta_validation_matches_a_fresh_scan() {
        let base = tree(&[("tracked", "old")]);
        for path in ["tracked", "added"] {
            for edit in [
                None,
                Some(file("old", false)),
                Some(file("new", false)),
                Some(file("new", true)),
            ] {
                let delta = edits(&[(path, edit)]);
                let current = apply_edits(&base, &delta);
                assert_eq!(
                    valid_delta(&base, &delta),
                    agent_edits(&base, &current).is_ok_and(|found| found == delta)
                );
            }
        }
    }

    #[test]
    fn store_round_trips_and_detects_damage() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store {
            dir: dir.path().to_path_buf(),
        };
        let id = store.put(b"hello")?;
        assert_eq!(store.put(b"hello")?, id);
        assert_eq!(store.get(&id)?, b"hello");
        fs::write(dir.path().join(id.to_string()), b"tampered")?;
        assert!(store.get(&id).is_err());
        assert!(store.put(b"hello").is_err());
        Ok(())
    }

    #[test]
    fn edit_records_reject_unknown_fields() -> io::Result<()> {
        let record = EditRecord::Write {
            blob: BlobId::of(b"x"),
            executable: true,
        };
        let text = serde_json::to_string(&record).map_err(io::Error::other)?;
        let back: EditRecord = serde_json::from_str(&text).map_err(io::Error::other)?;
        assert_eq!(back, record);
        let extra = text.replace("\"op\"", "\"extra\":1,\"op\"");
        assert!(serde_json::from_str::<EditRecord>(&extra).is_err());
        Ok(())
    }

    /// A session with base `a` (plain) and `run` (executable) and agent `one`.
    fn session_in(dir: &Path) -> io::Result<Session> {
        let mut base = tree(&[("a", "1")]);
        base.insert("run".into(), file("#!", true));
        let root = dir.join("s");
        create_private_dir(&root)?;
        populate(
            &root,
            "/repo".into(),
            &"a".repeat(40),
            &base,
            &Links::new(),
            &["one"],
        )?;
        Session::open(&root)
    }

    fn tamper(path: &Path, from: &str, to: &str) -> io::Result<()> {
        let text = fs::read_to_string(path)?;
        assert!(text.contains(from), "{from} not in {}", path.display());
        fs::write(path, text.replacen(from, to, 1))
    }

    #[test]
    fn session_identity_binds_modes_and_rejects_damage() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let session = session_in(dir.path())?;
        assert_eq!(identity::session(&session.record), session.record.identity);
        let file = session.meta().join(SESSION_FILE);
        // Only the mode changes: the core tree ID still matches.
        tamper(&file, "\"executable\": true", "\"executable\": false")?;
        let err = Session::open(&session.root).err();
        assert!(err.is_some_and(|err| err.to_string().contains("identity")));
        Ok(())
    }

    #[test]
    fn review_identity_binds_session_provenance_and_modes() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let session = session_in(dir.path())?;
        let (base, snapshot) = session.base()?;
        let mut inputs = agents(vec![("one", edits(&[("tool", Some(file("#!", true)))]))]);
        inputs.borrowed.push(Borrowed {
            repo: "/elsewhere".into(),
            commit: "b".repeat(40),
            source: "lib/x".into(),
            dest: "vendor/x".into(),
            file: file("borrowed", false),
        });
        let composed = compose_inputs(&base, &snapshot, &inputs)?;
        let saved = save_review(&session, "r1", &base, &inputs, &composed)?;
        let frozen = load_review(&session, &base, &snapshot, "r1")?;
        assert_eq!(frozen.record.identity, saved.identity);
        assert_eq!(frozen.record.session, session.record.identity);

        let file = session.meta().join(REVIEWS).join("r1").join(REVIEW_FILE);
        let original = fs::read_to_string(&file)?;
        for (from, to) in [
            ("/elsewhere", "/other"),
            ("\"executable\": true", "\"executable\": false"),
            (&session.record.identity.to_string(), &"0".repeat(64)),
        ] {
            fs::write(&file, &original)?;
            tamper(&file, from, to)?;
            assert!(
                load_review(&session, &base, &snapshot, "r1").is_err(),
                "{from}"
            );
        }
        Ok(())
    }

    /// A session with a five-line file `f` and agents `one` and `two`, each
    /// editing a different line of it.
    fn text_session(dir: &Path) -> io::Result<(Session, Tree, Snapshot, Inputs)> {
        let base = tree(&[("f", "1\n2\n3\n4\n5\n"), ("g", "g\n")]);
        let root = dir.join("s");
        create_private_dir(&root)?;
        populate(
            &root,
            "/repo".into(),
            &"a".repeat(40),
            &base,
            &Links::new(),
            &["one", "two"],
        )?;
        let session = Session::open(&root)?;
        let (base, snapshot) = session.base()?;
        let inputs = agents(vec![
            ("one", edits(&[("f", Some(file("x\n2\n3\n4\n5\n", false)))])),
            ("two", edits(&[("f", Some(file("1\n2\n3\n4\ny\n", false)))])),
        ]);
        Ok((session, base, snapshot, inputs))
    }

    /// Rewrites a saved review and gives it a matching identity, as a writer
    /// of that format would have.
    fn rewrite(
        session: &Session,
        review: &str,
        change: impl FnOnce(&mut ReviewRecord),
    ) -> io::Result<()> {
        let path = session.meta().join(REVIEWS).join(review).join(REVIEW_FILE);
        let mut record: ReviewRecord = read_json(&path)?;
        change(&mut record);
        record.identity = identity::review(&record);
        fs::write(
            &path,
            serde_json::to_vec_pretty(&record).map_err(io::Error::other)?,
        )
    }

    #[test]
    fn combined_reviews_replay_their_saved_result() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let (session, base, snapshot, inputs) = text_session(dir.path())?;
        let composed = compose_inputs(&base, &snapshot, &inputs)?;
        let saved = save_review(&session, "text", &base, &inputs, &composed)?;
        assert_eq!(saved.format, TEXT_REVIEW_FORMAT);
        assert_eq!(saved.combined_paths(), BTreeSet::from(["f"]));
        let frozen = load_review(&session, &base, &snapshot, "text")?;
        assert_eq!(frozen.candidate, composed.candidate);
        assert_eq!(frozen.result, composed.result);
        let merged = file("x\n2\n3\n4\ny\n", false);
        assert_eq!(frozen.result.get("f"), Some(&Some(merged)));

        // Reviews without combined text and sessions keep format 2.
        let plain = agents(vec![("one", edits(&[("g", Some(file("G\n", false)))]))]);
        let composed = compose_inputs(&base, &snapshot, &plain)?;
        let saved = save_review(&session, "plain", &base, &plain, &composed)?;
        assert_eq!(saved.format, REVIEW_FORMAT);
        assert_eq!(session.record.format, SESSION_FORMAT);
        load_review(&session, &base, &snapshot, "plain")?;
        rewrite(&session, "plain", |record| {
            record.format = TEXT_REVIEW_FORMAT;
        })?;
        let err = load_review(&session, &base, &snapshot, "plain").err();
        assert!(err.is_some_and(|err| err.to_string().contains("combined")));
        Ok(())
    }

    #[test]
    fn format_2_combined_reviews_still_load() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let (session, base, snapshot, inputs) = text_session(dir.path())?;
        let composed = compose_inputs(&base, &snapshot, &inputs)?;
        save_review(&session, "old", &base, &inputs, &composed)?;
        // What a writer before format 3 saved for the same work.
        rewrite(&session, "old", |record| record.format = REVIEW_FORMAT)?;
        let frozen = load_review(&session, &base, &snapshot, "old")?;
        assert_eq!(frozen.record.format, REVIEW_FORMAT);
        assert_eq!(frozen.result, composed.result);
        rewrite(&session, "old", |record| record.format = 1)?;
        assert!(load_review(&session, &base, &snapshot, "old").is_err());
        Ok(())
    }

    #[test]
    fn replay_refuses_damaged_or_mismatched_records() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let (session, base, snapshot, inputs) = text_session(dir.path())?;
        let composed = compose_inputs(&base, &snapshot, &inputs)?;
        save_review(&session, "r", &base, &inputs, &composed)?;
        let file_of = |name: &str| session.meta().join(REVIEWS).join(name).join(REVIEW_FILE);
        let original = fs::read(file_of("r"))?;
        let restore = || fs::write(file_of("r"), &original);
        let other = session.store.put(b"x\n2\nz\n4\ny\n")?;

        // A different merged result, recorded consistently.
        rewrite(&session, "r", |record| {
            record.result.insert(
                "f".into(),
                EditRecord::Write {
                    blob: other,
                    executable: false,
                },
            );
        })?;
        let err = load_review(&session, &base, &snapshot, "r").err();
        assert!(err.is_some_and(|err| err.to_string().contains("candidate differs")));

        // An input that no longer matches its revision and the candidate.
        restore()?;
        rewrite(&session, "r", |record| {
            if let Some(agent) = record.agents.get_mut(1) {
                agent.edits.insert(
                    "f".into(),
                    EditRecord::Write {
                        blob: other,
                        executable: false,
                    },
                );
            }
        })?;
        assert!(load_review(&session, &base, &snapshot, "r").is_err());

        // Another expected candidate.
        restore()?;
        let plain = CandidateId::for_snapshot(&snapshot);
        rewrite(&session, "r", |record| record.candidate = plain)?;
        assert!(load_review(&session, &base, &snapshot, "r").is_err());

        // A merged mode that differs from the base file's mode.
        restore()?;
        rewrite(&session, "r", |record| {
            if let Some(EditRecord::Write { executable, .. }) = record.result.get_mut("f") {
                *executable = true;
            }
        })?;
        assert!(load_review(&session, &base, &snapshot, "r").is_err());

        // Damaged bytes of the merged result.
        restore()?;
        load_review(&session, &base, &snapshot, "r")?;
        let merged = BlobId::of(b"x\n2\n3\n4\ny\n");
        fs::write(session.store.dir.join(merged.to_string()), b"damaged")?;
        let err = load_review(&session, &base, &snapshot, "r").err();
        assert!(err.is_some_and(|err| err.to_string().contains("does not match its name")));
        Ok(())
    }

    #[test]
    fn write_new_json_never_replaces() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("x.json");
        write_new_json(&path, &1)?;
        assert!(write_new_json(&path, &2).is_err());
        assert_eq!(read_json::<u32>(&path)?, 1);
        Ok(())
    }
}
