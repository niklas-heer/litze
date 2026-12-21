//! Turns `litze diff` output into display rows. Pure: no UI, no I/O.

/// What a patch line means, which decides its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `diff --git a/x b/x`: starts a file.
    File,
    /// `index`, `---`, `+++`, mode and rename lines.
    Meta,
    /// `@@ -a,b +c,d @@`.
    Hunk,
    Added,
    Removed,
    Context,
    /// `\ No newline at end of file` and anything unrecognised.
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub text: String,
    pub old: Option<u32>,
    pub new: Option<u32>,
}

/// A parsed patch with its totals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patch {
    pub lines: Vec<Line>,
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

/// Longest line shown; the rest stays available through "Copy patch".
pub const MAX_CHARS: usize = 400;

/// Starting numbers from `@@ -12,3 +14,5 @@`.
fn hunk_start(line: &str) -> Option<(u32, u32)> {
    let mut parts = line.split_whitespace().skip(1);
    let num = |p: &str, sign: char| -> Option<u32> {
        p.strip_prefix(sign)?.split(',').next()?.parse().ok()
    };
    Some((num(parts.next()?, '-')?, num(parts.next()?, '+')?))
}

fn clip(text: &str) -> String {
    let cutoff = text
        .char_indices()
        .nth(MAX_CHARS + 1)
        .map_or(text.len(), |(i, _)| i);
    let text = text[..cutoff].replace('\t', "    ");
    match text.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

pub fn parse(patch: &str) -> Patch {
    let mut out = Patch::default();
    let (mut old, mut new) = (0u32, 0u32);
    let mut in_hunk = false;
    for raw in patch.lines() {
        let (kind, o, n) = if raw.starts_with("diff ") {
            in_hunk = false;
            out.files += 1;
            (Kind::File, None, None)
        } else if raw.starts_with("@@") {
            in_hunk = true;
            if let Some((a, b)) = hunk_start(raw) {
                (old, new) = (a, b);
            }
            (Kind::Hunk, None, None)
        } else if !in_hunk {
            if raw.starts_with("index ") || raw.starts_with("--- ") || raw.starts_with("+++ ") {
                continue;
            }
            (Kind::Meta, None, None)
        } else if raw.starts_with('+') {
            out.added += 1;
            new += 1;
            (Kind::Added, None, Some(new - 1))
        } else if raw.starts_with('-') {
            out.removed += 1;
            old += 1;
            (Kind::Removed, Some(old - 1), None)
        } else if raw.starts_with(' ') || raw.is_empty() {
            old += 1;
            new += 1;
            (Kind::Context, Some(old - 1), Some(new - 1))
        } else {
            (Kind::Note, None, None)
        };
        out.lines.push(Line {
            kind,
            text: clip(raw),
            old: o,
            new: n,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = concat!(
        "diff --git a/src/api.rs b/src/api.rs\n",
        "index 1111111..2222222 100644\n",
        "--- a/src/api.rs\n",
        "+++ b/src/api.rs\n",
        "@@ -10,3 +10,4 @@ fn search()\n",
        " let q = query();\n",
        "-let r = old(q);\n",
        "+let r = new(q);\n",
        "+log(r);\n",
        " r\n",
        "\\ No newline at end of file\n",
        "diff --git a/new.txt b/new.txt\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/new.txt\n",
        "@@ -0,0 +1 @@\n",
        "+hello\n",
    );

    #[test]
    fn classifies_lines_and_counts() {
        let p = parse(SAMPLE);
        assert_eq!((p.files, p.added, p.removed), (2, 3, 1));
        let kinds: Vec<Kind> = p.lines.iter().map(|l| l.kind).collect();
        assert_eq!(&kinds[..2], &[Kind::File, Kind::Hunk]);
        assert_eq!(kinds[7], Kind::Note);
        assert_eq!(kinds[9], Kind::Meta);
    }

    #[test]
    fn numbers_follow_hunk_headers() {
        let p = parse(SAMPLE);
        let at = |i: usize| (p.lines[i].old, p.lines[i].new);
        assert_eq!(at(2), (Some(10), Some(10)));
        assert_eq!(at(3), (Some(11), None));
        assert_eq!(at(4), (None, Some(11)));
        assert_eq!(at(5), (None, Some(12)));
        assert_eq!(at(6), (Some(12), Some(13)));
        assert_eq!(p.lines.last().map(|l| l.new), Some(Some(1)));
    }

    #[test]
    fn long_lines_and_tabs_are_tamed() {
        let long = format!("@@ -1 +1 @@\n+\t{}", "x".repeat(MAX_CHARS * 2));
        let p = parse(&long);
        let text = &p.lines[1].text;
        assert!(text.starts_with("+    x"));
        assert_eq!(text.chars().count(), MAX_CHARS + 1);
    }

    #[test]
    fn empty_patch_is_empty() {
        assert_eq!(parse(""), Patch::default());
    }
}
