//! `advance`: carry every agent's live work onto the repository's current
//! `HEAD` in a fresh session.
//!
//! The original session and checkout are only read. For each agent and each
//! path it touched, Litze compares three versions.
//!
//! - ancestor: the old session base, or with `--after REVIEW` the agent's own
//!   frozen edit for paths committed as reviewed. Where `HEAD` holds the
//!   frozen result of a path that several agents combined, each contributing
//!   agent's own frozen version is its ancestor, although it differs from
//!   `HEAD`;
//! - ours: the agent's live workspace;
//! - theirs: the file at the new `HEAD`.
//!
//! Equal sides converge, a side equal to the ancestor yields to the other,
//! and bytes and executable bit are settled separately when all three exist.
//! When both sides changed the bytes of a UTF-8 text file present on all
//! three sides, [`litze::text::combine`] may join the independent changes;
//! it refuses overlapping ones. Anything else is a conflict. Every conflict,
//! shape and case problem is reported, naming each agent and path, before
//! the destination is created.
//! After writing, each new workspace is scanned again so that work hidden by a
//! newly ignored path is refused instead of silently dropped.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{
    Edits, File, Links, REVIEWS, Session, Tree, agent_edits, annotate, apply_edits, check_layout,
    create_private_dir, files, invalid, links, load_review, places, print_edits, save_base,
    session_root,
};

/// One agent's work, rebased onto the new `HEAD`.
struct Plan<'a> {
    agent: &'a str,
    /// Edits against the new `HEAD`.
    delta: Edits,
    /// Paths whose live text joined independent changes at `HEAD`.
    combined: Vec<String>,
    /// Places where one side already had the other's added lines.
    settled: Vec<String>,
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
    let (head, links) = files::snapshot(&repo, &commit)?;
    check_layout(&head, &head, &links)?;

    let mut ancestors: BTreeMap<String, Edits> = BTreeMap::new();
    for review in after {
        let frozen = load_review(&old, &base, &snapshot, review)?;
        for (agent, edits) in
            frozen_ancestors(&old, &frozen, review, &commit, &head, &links, &base)?
        {
            let known = ancestors.entry(agent).or_default();
            for (path, edit) in edits {
                // HEAD holds every included result, so overlapping reviews
                // agree unless an agent froze two versions of one path.
                if known.get(&path).is_some_and(|seen| *seen != edit) {
                    return Err(invalid(format!(
                        "--after {}: the reviews hold different frozen versions of {path} for one agent, so its ancestor is ambiguous. Advance after one of them",
                        after.join(", --after ")
                    )));
                }
                known.insert(path, edit);
            }
        }
    }
    drop(snapshot);
    let plans = plan(&old, &base, &head, &links, &ancestors)?;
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
    if let Err(err) = super::lock(&root, true)
        .and_then(|_guard| fill(&root, &old, &commit, &head, &links, &plans))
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
///
/// A path landed for an agent when `HEAD` holds either the agent's own
/// frozen version or the review's frozen result there. The second covers a
/// file that several agents changed and the review combined: each agent's
/// frozen version stays its ancestor, so only its later edits are carried.
fn frozen_ancestors(
    old: &Session,
    frozen: &super::Frozen,
    review: &str,
    commit: &str,
    head: &Tree,
    links: &Links,
    base: &Tree,
) -> io::Result<BTreeMap<String, Edits>> {
    let differ: Vec<&str> = frozen
        .result
        .iter()
        .filter(|(path, edit)| head.get(*path) != edit.as_ref() || links::covers(links, path))
        .map(|(path, _)| path.as_str())
        .collect();
    if !differ.is_empty()
        && (differ.len() == frozen.result.len()
            || differ
                .iter()
                .any(|path| head.get(*path) != base.get(*path) || links::covers(links, path)))
    {
        return Err(invalid(format!(
            "--after {review}: HEAD {commit} does not hold the frozen result at {}. Use --after when at least one path matches the review and the rest still match the old base",
            differ.join(", ")
        )));
    }
    let mut ancestors = BTreeMap::new();
    for agent in &frozen.record.agents {
        let mut edits = old.load_edits(&agent.edits)?;
        edits.retain(|path, edit| {
            let landed = head.get(path);
            landed == edit.as_ref()
                || (landed != base.get(path)
                    && frozen
                        .result
                        .get(path)
                        .is_some_and(|result| landed == result.as_ref()))
        });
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
    links: &Links,
    ancestors: &BTreeMap<String, Edits>,
) -> io::Result<Vec<Plan<'a>>> {
    let empty = Edits::new();
    let mut plans = Vec::new();
    let mut problems = Vec::new();
    for agent in &old.record.agents {
        let dir = old.root.join(agent);
        let frozen = ancestors.get(agent).unwrap_or(&empty);
        let live = match files::scan(&dir, base, &old.record.links).and_then(|mut current| {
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
        match rebase(base, head, links, &live, frozen) {
            Ok(rebased) => plans.push(Plan {
                agent,
                delta: rebased.delta,
                combined: rebased.combined,
                settled: rebased.settled,
            }),
            Err(reasons) => problems.extend(
                reasons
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

/// What [`rebase`] found for one agent; see the same fields of [`Plan`].
struct Rebased {
    delta: Edits,
    combined: Vec<String>,
    settled: Vec<String>,
}

/// One agent's edits against `head`, or a line per problem.
fn rebase(
    base: &Tree,
    head: &Tree,
    links: &Links,
    live: &Edits,
    frozen: &Edits,
) -> Result<Rebased, Vec<String>> {
    let mut merged = Edits::new();
    let mut combined = Vec::new();
    let mut settled = Vec::new();
    let mut problems = Vec::new();
    for path in live
        .keys()
        .chain(frozen.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let ancestor = frozen.get(path).map_or(base.get(path), Option::as_ref);
        let ours = live.get(path).map_or(base.get(path), Option::as_ref);
        let theirs = head.get(path);
        // A symlink isn't a file, but it isn't a deletion either.
        if links::covers(links, path) {
            if ours != ancestor {
                problems.push(format!(
                    "{path}: the agent changed this path, HEAD has a symlink there"
                ));
            }
            continue;
        }
        match merge(ancestor, ours, theirs) {
            Ok(Merged::Side(state)) => {
                merged.insert(path.clone(), state);
            }
            Ok(Merged::Combined(file)) => {
                if let (Some(old), Some(ours), Some(theirs)) = (ancestor, ours, theirs) {
                    let drafts: [places::Draft<'_>; 2] =
                        [("the agent", &ours.bytes), ("HEAD", &theirs.bytes)];
                    for line in places::settled(&old.bytes, &drafts) {
                        settled.push(format!("{path}: {line}"));
                    }
                }
                combined.push(path.clone());
                merged.insert(path.clone(), Some(file));
            }
            Err(reason) => problems.push(format!("{path}: {reason}")),
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    merged.retain(|path, file| head.get(path) != file.as_ref());
    // A combination that only reproduced HEAD carries nothing.
    combined.retain(|path| merged.contains_key(path));
    if merged.is_empty() {
        return Ok(Rebased {
            delta: merged,
            combined,
            settled,
        });
    }
    let tree = apply_edits(head, &merged);
    check_layout(head, &tree, links).map_err(|err| vec![err.to_string()])?;
    let delta = agent_edits(head, &tree).map_err(|err| vec![err.to_string()])?;
    Ok(Rebased {
        delta,
        combined,
        settled,
    })
}

/// How [`merge`] settled one path.
#[derive(Debug, PartialEq, Eq)]
enum Merged {
    /// One side's whole file, bytes and mode settled separately.
    Side(Option<File>),
    /// The agent's and `HEAD`'s independent text changes joined.
    Combined(File),
}

/// Three-way comparison of one path. Bytes and mode are settled
/// separately when all three sides exist; only then may independent text
/// changes combine.
fn merge(
    ancestor: Option<&File>,
    ours: Option<&File>,
    theirs: Option<&File>,
) -> Result<Merged, String> {
    if let Some(side) = pick(&ancestor, &ours, &theirs) {
        return Ok(Merged::Side(side.cloned()));
    }
    match (ancestor, ours, theirs) {
        (Some(ancestor), Some(ours), Some(theirs)) => {
            let Some(executable) =
                pick(&ancestor.executable, &ours.executable, &theirs.executable).copied()
            else {
                return Err("the agent and HEAD both changed its mode, differently".to_string());
            };
            if let Some(bytes) = pick(&ancestor.bytes, &ours.bytes, &theirs.bytes) {
                return Ok(Merged::Side(Some(File {
                    bytes: bytes.clone(),
                    executable,
                })));
            }
            litze::text::combine(&ancestor.bytes, &[&ours.bytes, &theirs.bytes])
                .map(|bytes| Merged::Combined(File { bytes, executable }))
                .ok_or_else(|| {
                    let drafts: [places::Draft<'_>; 2] =
                        [("the agent", &ours.bytes), ("HEAD", &theirs.bytes)];
                    format!(
                        "the agent and HEAD both changed it, differently\n    {}",
                        places::conflicts(&ancestor.bytes, &drafts).join("\n    ")
                    )
                })
        }
        (Some(_), None, _) => Err("the agent deleted it, HEAD changed it".to_string()),
        (Some(_), _, None) => Err("the agent changed it, HEAD deleted it".to_string()),
        _ => Err("the agent and HEAD both added it, differently".to_string()),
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
fn fill(
    root: &Path,
    old: &Session,
    commit: &str,
    head: &Tree,
    links: &Links,
    plans: &[Plan],
) -> io::Result<()> {
    let agents: Vec<&str> = old.record.agents.iter().map(String::as_str).collect();

    let mut problems = Vec::new();
    for plan in plans {
        let dir = root.join(plan.agent);
        if plan.delta.is_empty() {
            files::materialize(&dir, head, links)?;
            continue;
        }
        files::materialize(&dir, &apply_edits(head, &plan.delta), links)?;
        let found =
            files::scan(&dir, head, links).and_then(|current| agent_edits(head, &current))?;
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
        return save_base(root, old.record.repo.clone(), commit, head, links, &agents);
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
        if !plan.combined.is_empty() {
            println!(
                "  combined with independent changes at HEAD: {}",
                plan.combined.join(", ")
            );
        }
        for line in &plan.settled {
            println!("  {line}");
        }
    }
    println!("reviews: {}", root.join(REVIEWS).display());
    println!(
        "earlier reviews stay in the original session: {} and {}",
        old.root.join(REVIEWS).display(),
        old.meta().join(REVIEWS).display()
    );
    println!("The original session and checkout were not changed.");
    super::print_advice(root, head);
}
