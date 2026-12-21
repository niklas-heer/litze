//! Inspect the same bytes as a Git patch or a series of exact replacements.

use std::io::{self, Write};
use std::ops::Range;
use std::path::Path;

use litze::TextDiff;
use serde::Serialize;
use unicode_segmentation::UnicodeSegmentation;

use super::{
    Edits, File, Session, Tree, USAGE, affected, agent_edits, apply, change_of, files, identity,
    invalid, kind, load_review, verify_identity,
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
        let edits = agent_edits(&base, &files::scan(&session.root.join(name), &base)?)?;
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

fn inspect<'a>(base: &'a Tree, path: &'a str, edit: Option<&'a File>) -> io::Result<FileEdits<'a>> {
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
        for edit in diff.edits {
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
        let file = inspect(base, path, edit.as_ref())?;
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
