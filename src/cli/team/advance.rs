//! `advance`: carry every agent's live work onto the repository's current
//! `HEAD` in a fresh session.
//!
//! The original session and checkout are only read. For each agent and each
//! path it touched, the new workspace file follows a three-way rule over the
//! whole file:
//!
//! - ancestor: the old session base, or with `--after REVIEW` the agent's own
//!   frozen edit for paths committed as reviewed;
//! - ours: the agent's live workspace;
//! - theirs: the file at the new `HEAD`.
//!
//! Equal sides converge, a side equal to the ancestor yields to the other,
//! and bytes and executable bit are settled separately when both exist.
//! Anything else is a conflict. Every conflict, shape and case problem is
//! reported, naming each agent and path, before the destination is created.
//! After writing, each new workspace is scanned again so that work hidden by a
//! newly ignored path is refused instead of silently dropped.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{
    Edits, File, REVIEWS, Session, Tree, agent_edits, annotate, apply_edits, check_layout,
    create_private_dir, files, invalid, load_review, print_edits, save_base, session_root,
};

/// One agent's work, rebased onto the new `HEAD`.
struct Plan<'a> {
    agent: &'a str,
    /// Edits against the new `HEAD`.
    delta: Edits,
}

/// Runs `litze advance SESSION NEXT [--after REVIEW]` from the repository
/// root. The caller holds any session locks.
///
/// # Errors
///
/// Returns an actionable error for invalid input, conflicts, shape and case
/// problems, a review that was not committed as frozen, or a failed file
/// operation. On error nothing of NEXT remains and the original session and
/// checkout are unchanged.
pub(super) fn run(session: &Path, next: &Path, after: &[&str]) -> io::Result<()> {
    let target = session_root(next)?;
    let cwd = std::env::current_dir()?;
    let commit = files::head(&cwd)?;
    let old = Session::open(session)?;
    super::require_idle(&old)?;
    let repo = cwd.canonicalize()?;
    let _checkout = super::lock(&repo, false)?;
    if repo != Path::new(&old.record.repo) {
        return Err(invalid(format!(
            "run advance from the repository this session started in: {}",
            old.record.repo
        )));
    }
    let root = destination(&target, &repo, &old.root)?;
    let (base, snapshot) = old.base()?;
    let head = files::snapshot(&repo, &commit)?;
    check_layout(&head, &head)?;

    let mut ancestors: BTreeMap<String, Edits> = BTreeMap::new();
    for review in after {
        let frozen = load_review(&old, &base, &snapshot, review)?;
        for (agent, edits) in frozen_ancestors(&old, &frozen, review, &commit, &head, &base)? {
            // Every included edit agrees with HEAD, even for overlapping reviews.
            ancestors.entry(agent).or_default().extend(edits);
        }
    }
    drop(snapshot);
    let plans = plan(&old, &base, &head, &ancestors)?;
    drop(base);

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
    if let Err(err) =
        super::lock(&root, true).and_then(|_guard| fill(&root, &old, &commit, &head, &plans))
    {
        // The directory was created above, so everything in it is ours.
        fs::remove_dir_all(&root).ok();
        return Err(err);
    }
    report(&old, &root, &commit, &head, &plans, after, &ancestors);
    Ok(())
}

/// The absolute path of the new session, which must lie outside the
/// repository and the original session and must not exist yet.
fn destination(target: &Path, repo: &Path, old: &Path) -> io::Result<PathBuf> {
    let name = target
        .file_name()
        .ok_or_else(|| invalid("the session path needs a final name"))?;
    let parent = target
        .parent()
        .ok_or_else(|| invalid("the session path needs a parent directory"))?;
    let parent = parent
        .canonicalize()
        .map_err(|err| annotate(&err, &format!("session parent {}", parent.display())))?;
    if parent.starts_with(repo) {
        return Err(invalid(format!(
            "create the new session outside the repository {}",
            repo.display()
        )));
    }
    if parent.starts_with(old) {
        return Err(invalid(format!(
            "create the new session outside the original session {}",
            old.display()
        )));
    }
    let root = parent.join(name);
    if fs::symlink_metadata(&root).is_ok() {
        return Err(invalid(format!(
            "{} already exists; choose a new session path",
            root.display()
        )));
    }
    Ok(root)
}

/// Count only paths that actually landed. A partial commit leaves the
/// remaining paths on their original base. Reject any third version.
fn frozen_ancestors(
    old: &Session,
    frozen: &super::Frozen,
    review: &str,
    commit: &str,
    head: &Tree,
    base: &Tree,
) -> io::Result<BTreeMap<String, Edits>> {
    let differ: Vec<&str> = frozen
        .result
        .iter()
        .filter(|(path, edit)| head.get(*path) != edit.as_ref())
        .map(|(path, _)| path.as_str())
        .collect();
    if !differ.is_empty()
        && (differ.len() == frozen.result.len()
            || differ.iter().any(|path| head.get(*path) != base.get(*path)))
    {
        return Err(invalid(format!(
            "--after {review}: HEAD {commit} does not hold the frozen result at {}. Use --after when at least one path matches the review and the rest still match the old base",
            differ.join(", ")
        )));
    }
    let mut ancestors = BTreeMap::new();
    for agent in &frozen.record.agents {
        let mut edits = old.load_edits(&agent.edits)?;
        edits.retain(|path, edit| head.get(path) == edit.as_ref());
        ancestors.insert(agent.name.clone(), edits);
    }
    Ok(ancestors)
}

/// Rebases every agent's live work onto `head`, or reports every problem at
/// once without creating anything.
fn plan<'a>(
    old: &'a Session,
    base: &Tree,
    head: &Tree,
    ancestors: &BTreeMap<String, Edits>,
) -> io::Result<Vec<Plan<'a>>> {
    let empty = Edits::new();
    let mut plans = Vec::new();
    let mut problems = Vec::new();
    for agent in &old.record.agents {
        let dir = old.root.join(agent);
        let frozen = ancestors.get(agent).unwrap_or(&empty);
        let live = match files::scan(&dir, base).and_then(|mut current| {
            // A newly ignored addition is tracked once its review lands.
            // Read it explicitly so ignoring it cannot imply deletion.
            for (path, file) in frozen {
                if let Some(file) = file {
                    if !base.contains_key(path) && !current.contains_key(path) {
                        if let Some(found) = files::read_tracked(&dir, path, file.executable)? {
                            current.insert(path.clone(), found);
                        }
                    }
                }
            }
            agent_edits(base, &current)
        }) {
            Ok(live) => live,
            Err(err) => {
                problems.push(format!(
                    "agent {agent}: cannot read {}: {err}",
                    dir.display()
                ));
                continue;
            }
        };
        match rebase(base, head, &live, frozen) {
            Ok(delta) => plans.push(Plan { agent, delta }),
            Err(lines) => problems.extend(
                lines
                    .into_iter()
                    .map(|line| format!("agent {agent}: {line}")),
            ),
        }
    }
    if problems.is_empty() {
        return Ok(plans);
    }
    Err(invalid(format!(
        "cannot advance; nothing was created. Litze never picks a side:\n  {}\nSettle each path in the agent's workspace, or commit the agent's version, then advance again.",
        problems.join("\n  ")
    )))
}

/// One agent's edits against `head`, or a line per problem.
fn rebase(base: &Tree, head: &Tree, live: &Edits, frozen: &Edits) -> Result<Edits, Vec<String>> {
    let mut merged = Edits::new();
    let mut problems = Vec::new();
    for path in live
        .keys()
        .chain(frozen.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let ancestor = frozen.get(path).map_or(base.get(path), Option::as_ref);
        let ours = live.get(path).map_or(base.get(path), Option::as_ref);
        let theirs = head.get(path);
        match merge(ancestor, ours, theirs) {
            Ok(state) => {
                merged.insert(path.clone(), state);
            }
            Err(reason) => problems.push(format!("{path}: {reason}")),
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    merged.retain(|path, file| head.get(path) != file.as_ref());
    if merged.is_empty() {
        return Ok(merged);
    }
    let tree = apply_edits(head, &merged);
    check_layout(head, &tree).map_err(|err| vec![err.to_string()])?;
    agent_edits(head, &tree).map_err(|err| vec![err.to_string()])
}

/// The three-way rule over whole files. Bytes and mode are settled
/// separately when all three sides exist.
fn merge(
    ancestor: Option<&File>,
    ours: Option<&File>,
    theirs: Option<&File>,
) -> Result<Option<File>, &'static str> {
    if let Some(side) = pick(&ancestor, &ours, &theirs) {
        return Ok(side.cloned());
    }
    match (ancestor, ours, theirs) {
        (Some(ancestor), Some(ours), Some(theirs)) => {
            match (
                pick(&ancestor.bytes, &ours.bytes, &theirs.bytes),
                pick(&ancestor.executable, &ours.executable, &theirs.executable),
            ) {
                (Some(bytes), Some(executable)) => Ok(Some(File {
                    bytes: bytes.clone(),
                    executable: *executable,
                })),
                _ => Err("the agent and HEAD both changed it, differently"),
            }
        }
        (Some(_), None, _) => Err("the agent deleted it, HEAD changed it"),
        (Some(_), _, None) => Err("the agent changed it, HEAD deleted it"),
        _ => Err("the agent and HEAD both added it, differently"),
    }
}

/// The side a three-way choice settles on, if any.
fn pick<'v, T: PartialEq>(ancestor: &'v T, ours: &'v T, theirs: &'v T) -> Option<&'v T> {
    if ours == theirs || theirs == ancestor {
        Some(ours)
    } else if ours == ancestor {
        Some(theirs)
    } else {
        None
    }
}

/// Fills the freshly created `root`, then checks that a scan of each new
/// workspace finds exactly the carried edits.
fn fill(root: &Path, old: &Session, commit: &str, head: &Tree, plans: &[Plan]) -> io::Result<()> {
    let agents: Vec<&str> = old.record.agents.iter().map(String::as_str).collect();

    let mut problems = Vec::new();
    for plan in plans {
        let dir = root.join(plan.agent);
        if plan.delta.is_empty() {
            files::materialize(&dir, head)?;
            continue;
        }
        files::materialize(&dir, &apply_edits(head, &plan.delta))?;
        let found = files::scan(&dir, head).and_then(|current| agent_edits(head, &current))?;
        let missing: Vec<&str> = plan
            .delta
            .iter()
            .filter(|(path, edit)| found.get(*path) != Some(*edit))
            .map(|(path, _)| path.as_str())
            .chain(
                found
                    .keys()
                    .filter(|path| !plan.delta.contains_key(*path))
                    .map(String::as_str),
            )
            .collect();
        if !missing.is_empty() {
            problems.push(format!("agent {}: {}", plan.agent, missing.join(", ")));
        }
    }
    if problems.is_empty() {
        if files::head(Path::new(&old.record.repo))? != commit {
            return Err(invalid(
                "HEAD moved while advancing. Pause Git writes and retry.",
            ));
        }
        return save_base(root, old.record.repo.clone(), commit, head, &agents);
    }
    Err(invalid(format!(
        "cannot advance; nothing was created. A scan of the new workspaces would not carry this work, probably because a .gitignore at HEAD now ignores it:\n  {}\nMove or rename the files in the agent's workspace, or commit an exception, then advance again.",
        problems.join("\n  ")
    )))
}

fn report(
    old: &Session,
    root: &Path,
    commit: &str,
    head: &Tree,
    plans: &[Plan],
    after: &[&str],
    ancestors: &BTreeMap<String, Edits>,
) {
    println!(
        "advanced session {} (commit {}) to {} at commit {commit} with {} file(s)",
        old.root.display(),
        old.record.commit,
        root.display(),
        head.len()
    );
    if !after.is_empty() {
        let review = after.join(", ");
        let names: Vec<&str> = ancestors.keys().map(String::as_str).collect();
        println!(
            "after review {review}: its frozen edits are the ancestor for {}",
            names.join(", ")
        );
    }
    for plan in plans {
        println!(
            "agent {}: {} carried path(s), {}",
            plan.agent,
            plan.delta.len(),
            root.join(plan.agent).display()
        );
        print_edits(head, &plan.delta);
    }
    println!("reviews: {}", root.join(REVIEWS).display());
    println!(
        "earlier reviews stay in the original session: {} and {}",
        old.root.join(REVIEWS).display(),
        old.meta().join(REVIEWS).display()
    );
    println!("The original session and checkout were not changed.");
}
