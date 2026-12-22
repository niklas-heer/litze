//! One scan serves both terminal output and desktop integrations.
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use super::report::{Agent, Change, Overlap, Review, Status, VERSION};
use super::{
    Edits, REVIEWS, Session, Tree, agent_edits, apply, change_of, files, identity, invalid, kind,
    load_review,
};

fn changes(base: &Tree, edits: &Edits) -> Vec<Change> {
    edits
        .iter()
        .map(|(path, file)| Change {
            path: path.clone(),
            kind: kind(base, path, file.as_ref()).into(),
        })
        .collect()
}

pub(super) fn run(path: &Path, json: bool) -> io::Result<()> {
    let session = Session::open(path)?;
    let (base, snapshot) = session.base()?;
    let mut touched: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut live = BTreeMap::new();
    let mut agents = Vec::new();
    for name in &session.record.agents {
        let captured = files::scan(&session.root.join(name), &base, &session.record.links)
            .and_then(|current| agent_edits(&base, &current))
            .and_then(|edits| Ok((change_of(&snapshot, name, &edits)?.revision_id(), edits)));
        let mut agent = Agent {
            name: name.clone(),
            ..Agent::default()
        };
        match captured {
            Ok((revision, edits)) => {
                for path in edits.keys() {
                    touched.entry(path.clone()).or_default().push(name.clone());
                }
                live.insert(
                    name,
                    identity::work(name, &revision, &identity::records(&edits)),
                );
                agent.revision = Some(revision.to_string());
                agent.changes = changes(&base, &edits);
            }
            Err(err) => agent.error = Some(err.to_string()),
        }
        agents.push(agent);
    }
    let overlaps = touched
        .into_iter()
        .filter(|(_, names)| names.len() > 1)
        .map(|(path, agents)| Overlap { path, agents })
        .collect();
    let reviews = reviews(&session, &base, &snapshot, &live)?;
    let pending = apply::pending_review(&session.meta())?;
    if let Some((name, id)) = &pending {
        let saved = reviews
            .iter()
            .find(|r| r.name == *name && r.error.is_none());
        if saved.map(|r| &r.identity) != Some(id) {
            return Err(invalid(format!(
                "pending apply does not match saved review {name}"
            )));
        }
    }
    let report = Status {
        version: VERSION,
        session: session
            .root
            .to_str()
            .ok_or_else(|| invalid("session path is not UTF-8"))?
            .into(),
        pending: pending.is_some(),
        pending_review: pending.map(|(name, _)| name),
        head: files::head(Path::new(&session.record.repo)).ok(),
        repo: session.record.repo,
        commit: session.record.commit,
        identity: session.record.identity.to_string(),
        agents,
        reviews,
        overlaps,
    };
    let mut out = io::stdout().lock();
    if json {
        serde_json::to_writer(&mut out, &report)?;
        writeln!(out)?;
    } else {
        print(&mut out, &report)?;
    }
    out.flush()?;
    let unreadable: Vec<_> = report
        .agents
        .iter()
        .filter(|a| a.error.is_some())
        .map(|a| a.name.as_str())
        .collect();
    if !unreadable.is_empty() {
        return Err(invalid(format!(
            "cannot read the workspace of {}; fix the problem shown above and run status again",
            unreadable.join(", ")
        )));
    }
    let damaged: Vec<_> = report
        .reviews
        .iter()
        .filter(|r| r.error.is_some())
        .map(|r| r.name.as_str())
        .collect();
    if !damaged.is_empty() {
        return Err(invalid(format!(
            "review(s) {} are invalid",
            damaged.join(", ")
        )));
    }
    Ok(())
}

fn reviews(
    session: &Session,
    base: &Tree,
    snapshot: &litze::Snapshot,
    live: &BTreeMap<&String, identity::Digest>,
) -> io::Result<Vec<Review>> {
    let mut names = fs::read_dir(session.meta().join(REVIEWS))?
        .map(|entry| {
            entry?
                .file_name()
                .into_string()
                .map_err(|_| invalid("non-UTF-8 review name"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    let mut reviews = Vec::new();
    for name in names {
        let mut saved = Review {
            name,
            ..Review::default()
        };
        match load_review(session, base, snapshot, &saved.name) {
            Ok(frozen) => {
                let record = frozen.record;
                saved.identity = record.identity.to_string();
                saved.candidate = record.candidate.to_string();
                saved.changes = changes(base, &frozen.result);
                saved.combined = record
                    .combined_paths()
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                saved.borrowed = record.borrowed.len();
                saved.sources = record
                    .borrowed
                    .into_iter()
                    .map(|b| super::report::BorrowedFile {
                        repo: b.repo,
                        commit: b.commit,
                        source: b.source,
                        dest: b.dest,
                    })
                    .collect();
                for a in record.agents {
                    let recorded = identity::work(&a.name, &a.revision, &a.edits);
                    let moved = live.get(&a.name).is_some_and(|now| *now != recorded);
                    if moved {
                        saved.changed_since.push(a.name.clone());
                    }
                    saved
                        .revisions
                        .insert(a.name.clone(), a.revision.to_string());
                    saved.agents.push(a.name);
                }
            }
            Err(err) => saved.error = Some(err.to_string()),
        }
        reviews.push(saved);
    }
    Ok(reviews)
}

fn print(out: &mut impl Write, report: &Status) -> io::Result<()> {
    writeln!(
        out,
        "session {} from {} at commit {}, identity {:.12}",
        report.session, report.repo, report.commit, report.identity
    )?;
    if let Some(name) = &report.pending_review {
        writeln!(
            out,
            "apply interrupted: run litze recover {} {name} from the original checkout",
            report.session
        )?;
    }
    match &report.head {
        Some(head) if head != &report.commit => writeln!(
            out,
            "HEAD moved to {head}. Use litze advance to continue in a new session."
        )?,
        None => writeln!(out, "The original Git checkout is unavailable.")?,
        _ => {}
    }
    for agent in &report.agents {
        let name = &agent.name;
        if let Some(err) = &agent.error {
            writeln!(
                out,
                "agent {name}: cannot read {}/{name}: {err}",
                report.session
            )?;
        } else if let Some(revision) = &agent.revision {
            writeln!(
                out,
                "agent {name}: {} changed path(s), revision {revision}",
                agent.changes.len()
            )?;
            for edit in &agent.changes {
                writeln!(out, "  {} {}", edit.kind, edit.path)?;
            }
        }
    }
    if report.overlaps.is_empty() {
        writeln!(out, "overlapping paths: none")?;
    } else {
        writeln!(
            out,
            "overlapping paths (try combines independent text edits):"
        )?;
        for entry in &report.overlaps {
            writeln!(out, "  {}: {}", entry.path, entry.agents.join(", "))?;
        }
    }
    if report.reviews.is_empty() {
        return writeln!(out, "reviews: none");
    }
    writeln!(out, "reviews:")?;
    for r in &report.reviews {
        if let Some(err) = &r.error {
            writeln!(out, "  {}: INVALID: {err}", r.name)?;
        } else {
            let labels: Vec<_> = r
                .revisions
                .iter()
                .map(|(name, id)| {
                    let note = if r.changed_since.contains(name) {
                        " (changed since)"
                    } else {
                        ""
                    };
                    format!("{name}@{id:.12}{note}")
                })
                .collect();
            let from = if r.borrowed > 0 {
                format!(", {} --from file(s)", r.borrowed)
            } else {
                String::new()
            };
            writeln!(
                out,
                "  {}: identity {:.12}, candidate {}, {} changed path(s), agents {}{from}",
                r.name,
                r.identity,
                r.candidate,
                r.changes.len(),
                labels.join(" ")
            )?;
            for path in &r.combined {
                writeln!(out, "    combined text edits in {path}")?;
            }
        }
    }
    Ok(())
}
