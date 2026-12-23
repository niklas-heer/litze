//! Inspect the same bytes as a Git patch or a series of exact replacements.

use std::io::{self, Write};
use std::ops::Range;
use std::path::Path;

use litze::TextDiff;
use litze::text::Edit;
use serde::Serialize;
use unicode_segmentation::UnicodeSegmentation;

use super::{
    Edits, File, META, REVIEWS, SESSION_FILE, Session, Tree, USAGE, affected, agent_edits, apply,
    change_of, files, identity, invalid, kind, load_review, verify_identity,
};

#[derive(Serialize)]
#[serde(untagged)]
enum Source<'a> {
    Review {
        review: &'a str,
        identity: String,
    },
    Draft {
        agent: &'a str,
        revision: String,
        work: String,
    },
}

/// The session and draft that `dir` belongs to, as arguments for [`run`].
pub(super) fn locate(dir: &Path) -> io::Result<Vec<String>> {
    let dir = dir.canonicalize()?;
    for root in dir.ancestors() {
        if !root.join(META).join(SESSION_FILE).is_file() {
            continue;
        }
        // A name that isn't UTF-8 is no agent or review. Don't skip over it.
        let mut parts = dir
            .strip_prefix(root)
            .map_err(|err| invalid(err.to_string()))?
            .iter()
            .map(|part| part.to_str().unwrap_or_default());
        let session = root
            .to_str()
            .ok_or_else(|| invalid("the session path must be UTF-8"))?
            .to_string();
        return match (parts.next(), parts.next()) {
            (Some(""), _) | (Some(REVIEWS), Some("")) => break,
            (Some(REVIEWS), Some(review)) => Ok(vec![session, review.to_string()]),
            (Some(agent), _) if agent != REVIEWS && agent != META => {
                Ok(vec![session, "--agent".to_string(), agent.to_string()])
            }
            _ => break,
        };
    }
    Err(invalid(format!(
        "{} is not inside an agent or review directory of a session, so name one\n{USAGE}",
        dir.display()
    )))
}

pub(super) fn run(path: &Path, args: &[&str]) -> io::Result<()> {
    let (name, live, flags) = match args {
        ["--agent", name, flags @ ..] => (*name, true, flags),
        [name, flags @ ..] if !name.starts_with('-') => (*name, false, flags),
        _ => return Err(invalid(USAGE)),
    };
    let mut expected = None;
    let mut format = None;
    let mut flags = flags.iter().copied();
    while let Some(flag) = flags.next() {
        match flag {
            "--identity" if !live && expected.is_none() => {
                expected = Some(flags.next().ok_or_else(|| invalid(USAGE))?);
            }
            "--edits" | "--json" if format.is_none() => format = Some(flag),
            _ => return Err(invalid(USAGE)),
        }
    }
    let session = Session::open(path)?;
    let (base, snapshot) = session.base()?;
    let (source, result) = if live {
        if !session.record.agents.iter().any(|known| known == name) {
            return Err(invalid(format!("agent {name} is not part of this session")));
        }
        let edits = agent_edits(
            &base,
            &files::scan(&session.root.join(name), &base, &session.record.links)?,
        )?;
        let revision = change_of(&snapshot, name, &edits)?.revision_id();
        let work = identity::work(name, &revision, &identity::records(&edits));
        (
            Source::Draft {
                agent: name,
                revision: revision.to_string(),
                work: work.to_string(),
            },
            edits,
        )
    } else {
        let frozen = load_review(&session, &base, &snapshot, name)?;
        verify_identity(&frozen, expected)?;
        (
            Source::Review {
                review: name,
                identity: frozen.record.identity.to_string(),
            },
            frozen.result,
        )
    };
    let mut out = io::BufWriter::new(io::stdout().lock());
    if let Some(format) = format {
        describe(
            &mut out,
            &session.record.commit,
            &source,
            &base,
            &result,
            format == "--json",
        )?;
    } else {
        let (old, new) = affected(&base, &result);
        out.write_all(&apply::patch(&session.record.commit, &old, &new)?)?;
    }
    out.flush()
}

#[derive(Serialize)]
struct Span<'a> {
    start: usize,
    end: usize,
    line: usize,
    column: usize,
    text: &'a str,
}

#[derive(Serialize)]
struct Replacement<'a> {
    old: Span<'a>,
    new: Span<'a>,
}

/// Ranges arrive in order, so each unchanged prefix is counted only once.
struct Cursor<'a> {
    text: &'a str,
    offset: usize,
    line: usize,
    column: usize,
}

impl<'a> Cursor<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            offset: 0,
            line: 1,
            column: 1,
        }
    }

    fn span(&mut self, range: Range<usize>) -> io::Result<Span<'a>> {
        let error = || invalid("invalid text edit range");
        let prefix = self.text.get(self.offset..range.start).ok_or_else(error)?;
        if let Some((_, tail)) = prefix.rsplit_once('\n') {
            self.line += prefix.bytes().filter(|&b| b == b'\n').count();
            self.column = 1 + tail.graphemes(true).count();
        } else {
            self.column += prefix.graphemes(true).count();
        }
        self.offset = range.start;
        Ok(Span {
            start: range.start,
            end: range.end,
            line: self.line,
            column: self.column,
            text: self.text.get(range).ok_or_else(error)?,
        })
    }
}

#[derive(Serialize)]
struct FileEdits<'a> {
    path: &'a str,
    kind: &'static str,
    before_bytes: usize,
    after_bytes: usize,
    binary: bool,
    edits: Vec<Replacement<'a>>,
}

/// An edit with its lengths in graphemes.
struct Joined {
    edit: Edit,
    old: usize,
    new: usize,
    /// Unchanged graphemes since the previous edit, if on the same line.
    gap: Option<usize>,
}

/// Joins edits around text that only matches by chance, so a rewritten line
/// reads as one replacement. The unchanged stretch must be no longer than
/// the edits on both sides and stay on one line. The exact edits still go
/// to `--json` and to merges.
fn readable(diff: &TextDiff<'_>) -> io::Result<Vec<Edit>> {
    let count = |text: &str, range: Range<usize>| {
        text.get(range)
            .map(|part| part.graphemes(true).count())
            .ok_or_else(|| invalid("invalid text edit range"))
    };
    // Measure each unchanged stretch once, however often edits join.
    let mut joined: Vec<Joined> = Vec::new();
    let mut at = 0;
    for edit in &diff.edits {
        let gap = at..edit.old.start;
        at = edit.old.end;
        let line_break = diff
            .before
            .get(gap.clone())
            .is_none_or(|text| text.contains('\n'));
        let mut next = Joined {
            old: count(diff.before, edit.old.clone())?,
            new: count(diff.after, edit.new.clone())?,
            gap: if line_break {
                None
            } else {
                Some(count(diff.before, gap)?)
            },
            edit: edit.clone(),
        };
        while let (Some(last), Some(kept)) = (joined.last(), next.gap) {
            if kept > last.old.max(last.new).min(next.old.max(next.new)) {
                break;
            }
            next = Joined {
                edit: Edit {
                    old: last.edit.old.start..next.edit.old.end,
                    new: last.edit.new.start..next.edit.new.end,
                },
                old: last.old + kept + next.old,
                new: last.new + kept + next.new,
                gap: last.gap,
            };
            joined.pop();
        }
        joined.push(next);
    }
    Ok(joined.into_iter().map(|joined| joined.edit).collect())
}

fn inspect<'a>(
    base: &'a Tree,
    path: &'a str,
    edit: Option<&'a File>,
    exact: bool,
) -> io::Result<FileEdits<'a>> {
    let before = base.get(path).map_or(&[][..], |f| f.bytes.as_slice());
    let after = edit.map_or(&[][..], |f| f.bytes.as_slice());
    let diff = TextDiff::between(before, after);
    let mut file = FileEdits {
        path,
        kind: kind(base, path, edit),
        before_bytes: before.len(),
        after_bytes: after.len(),
        binary: diff.is_none(),
        edits: Vec::new(),
    };
    if let Some(diff) = diff {
        let mut old = Cursor::new(diff.before);
        let mut new = Cursor::new(diff.after);
        let edits = if exact { diff.edits } else { readable(&diff)? };
        for edit in edits {
            file.edits.push(Replacement {
                old: old.span(edit.old)?,
                new: new.span(edit.new)?,
            });
        }
    }
    Ok(file)
}

fn describe(
    out: &mut impl Write,
    commit: &str,
    source: &Source<'_>,
    base: &Tree,
    result: &Edits,
    json: bool,
) -> io::Result<()> {
    // Stream one file at a time. Verify the review before emitting any data.
    if json {
        write!(out, "{{\"version\":1,\"commit\":\"{commit}\",\"source\":")?;
        serde_json::to_writer(&mut *out, source)?;
        write!(out, ",\"files\":[")?;
    }
    for (i, (path, edit)) in result.iter().enumerate() {
        let file = inspect(base, path, edit.as_ref(), json)?;
        if json {
            if i != 0 {
                write!(out, ",")?;
            }
            serde_json::to_writer(&mut *out, &file)?;
        } else {
            writeln!(out, "{} {}", file.kind, path)?;
            if file.binary {
                writeln!(
                    out,
                    "  binary  {} → {} bytes",
                    file.before_bytes, file.after_bytes
                )?;
            } else if file.edits.is_empty() {
                writeln!(out, "  empty file")?;
            }
            for Replacement { old, new } in file.edits {
                writeln!(
                    out,
                    "  {}:{} → {}:{}  {} → {}",
                    old.line,
                    old.column,
                    new.line,
                    new.column,
                    excerpt(old.text),
                    excerpt(new.text)
                )?;
            }
        }
    }
    if json {
        writeln!(out, "]}}")?;
    }
    Ok(())
}

fn excerpt(text: &str) -> String {
    let cut = text
        .grapheme_indices(true)
        .enumerate()
        .find(|(i, (offset, g))| *i == 80 || offset + g.len() > 320);
    if let Some((_, (offset, _))) = cut {
        let prefix = text.get(..offset).unwrap_or_default();
        format!("{prefix:?}… ({} bytes)", text.len())
    } else {
        format!("{text:?}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(before: &str, after: &str) -> io::Result<Vec<(String, String)>> {
        let diff = TextDiff::between(before.as_bytes(), after.as_bytes())
            .ok_or_else(|| invalid("not text"))?;
        let edits = readable(&diff)?;
        assert_eq!(
            litze::text::replay(before, after, &edits).as_deref(),
            Ok(after)
        );
        Ok(edits
            .into_iter()
            .map(|edit| {
                let text = |text: &str, range: Range<usize>| {
                    text.get(range).unwrap_or_default().to_string()
                };
                (text(before, edit.old), text(after, edit.new))
            })
            .collect())
    }

    fn pairs(entries: &[(&str, &str)]) -> Vec<(String, String)> {
        entries
            .iter()
            .map(|(old, new)| ((*old).to_string(), (*new).to_string()))
            .collect()
    }

    #[test]
    fn rewritten_lines_read_as_one_replacement() -> io::Result<()> {
        assert_eq!(
            read(
                "## Run an agent in a managed tmux session\n",
                "## Renamed title\n"
            )?,
            pairs(&[("un an agent in a managed tmux session", "enamed title")])
        );
        // A line break separates changes, however large they are.
        let found = read("a long first line\nshort\n", "other words\nchanged\n")?;
        assert!(
            found.iter().all(|(old, _)| !old.contains('\n')),
            "{found:?}"
        );
        Ok(())
    }

    #[test]
    fn small_separate_edits_stay_separate() -> io::Result<()> {
        assert_eq!(read("Ctrl+F\n", "Ctrl+K\n")?, pairs(&[("F", "K")]));
        assert_eq!(
            read("search(10, 40)", "search(20, 60)")?,
            pairs(&[("1", "2"), ("4", "6")])
        );
        assert_eq!(
            read("limit: 0, icon: false", "limit: 2, icon: true")?.len(),
            2
        );
        Ok(())
    }
}
