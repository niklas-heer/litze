//! Turns `litze diff` output into display rows. Pure: no UI, no I/O.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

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
    /// Byte ranges of `text` that changed within an added or removed line, sorted and disjoint.
    /// A trailing `…` is marked when more changes lie past the visible part.
    pub marks: Vec<Range<usize>>,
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

/// Characters kept before the first change when a long line is shown from the middle.
const LEAD: usize = 40;
/// Bound detailed comparisons over the whole patch. When this runs out,
/// the shared ends still identify a single replacement in linear time.
const BUDGET: u64 = litze::text::WORK_LIMIT / 2;
/// A line with more than this percentage of its graphemes changed (ignoring indentation) is
/// shown without inner marks: the line colour already says it all, and scattered matches
/// would mislead. Changes made only of whitespace are always marked, since nothing else
/// shows them.
const MAX_CHANGED_PERCENT: usize = 50;
/// Lines of a removed run and an added run are paired only when this similar (a Dice score
/// of byte pairs, in percent). Unpaired lines keep their plain colours.
const MIN_SIMILAR_PERCENT: usize = 50;
/// Largest removed × added run aligned by similarity. Larger equal runs pair line by line;
/// larger unequal runs stay plain.
const MAX_CELLS: usize = 4096;
/// Bytes from each end of a line that its similarity looks at.
const SAMPLE: usize = 1024;

/// Starting numbers from `@@ -12,3 +14,5 @@`.
fn hunk_start(line: &str) -> Option<(u32, u32)> {
    let mut parts = line.split_whitespace().skip(1);
    let num = |p: &str, sign: char| -> Option<u32> {
        p.strip_prefix(sign)?.split(',').next()?.parse().ok()
    };
    Some((num(parts.next()?, '-')?, num(parts.next()?, '+')?))
}

/// One classified patch line before display: `raw` still holds the full original text.
struct Row<'a> {
    kind: Kind,
    raw: &'a str,
    old: Option<u32>,
    new: Option<u32>,
}

pub fn parse(patch: &str) -> Patch {
    let mut out = Patch::default();
    let rows = classify(patch, &mut out);
    let marks = changes(&rows);
    out.lines = rows
        .iter()
        .zip(marks)
        .map(|(row, marks)| {
            let (text, marks) = render(row.raw, &marks);
            Line {
                kind: row.kind,
                text,
                old: row.old,
                new: row.new,
                marks,
            }
        })
        .collect();
    out
}

fn classify<'a>(patch: &'a str, out: &mut Patch) -> Vec<Row<'a>> {
    let mut rows = Vec::new();
    let (mut old, mut new) = (0u32, 0u32);
    let mut in_hunk = false;
    for raw in patch.split_terminator('\n') {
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
        rows.push(Row {
            kind,
            raw,
            old: o,
            new: n,
        });
    }
    rows
}

/// Changed byte ranges of each row's `raw` text, found by pairing lines of each run of removed
/// lines with the run of added lines that follows it. `\ No newline` notes may sit in a run.
fn changes(rows: &[Row]) -> Vec<Vec<Range<usize>>> {
    let mut marks = vec![Vec::new(); rows.len()];
    let mut budget = BUDGET;
    let mut cells = 4 * MAX_CELLS;
    let run = |from: usize, kind: Kind| {
        let mut picked = Vec::new();
        let mut j = from;
        while j < rows.len() && (rows[j].kind == kind || rows[j].kind == Kind::Note) {
            if rows[j].kind == kind {
                picked.push(j);
            }
            j += 1;
        }
        (picked, j)
    };
    let mut i = 0;
    while i < rows.len() {
        if rows[i].kind != Kind::Removed {
            i += 1;
            continue;
        }
        let (removed, j) = run(i, Kind::Removed);
        let (added, end) = run(j, Kind::Added);
        let content = |id: usize| &rows[id].raw[1..];
        for (o, n) in pairs(&removed, &added, content, &mut cells) {
            let (a, b) = (content(o), content(n));
            let found = edits(a, b, &mut budget);
            let (olds, news): (Vec<_>, Vec<_>) = found.into_iter().unzip();
            marks[o] = keep(a, olds);
            marks[n] = keep(b, news);
        }
        i = end;
    }
    marks
}

/// Pairs removed with added lines in order, keeping only similar pairs, so lines that were
/// dropped or inserted inside a run are not matched against unrelated neighbours.
fn pairs<'a>(
    removed: &[usize],
    added: &[usize],
    content: impl Fn(usize) -> &'a str,
    cells: &mut usize,
) -> Vec<(usize, usize)> {
    let (r, a) = (removed.len(), added.len());
    if r == 0 || a == 0 {
        return Vec::new();
    }
    let cost = r.saturating_mul(a);
    if cost == 1 || cost > MAX_CELLS || cost > *cells {
        return if r == a {
            removed.iter().copied().zip(added.iter().copied()).collect()
        } else {
            Vec::new()
        };
    }
    *cells -= cost;
    let olds: Vec<Vec<u16>> = removed.iter().map(|&id| bigrams(content(id))).collect();
    let news: Vec<Vec<u16>> = added.iter().map(|&id| bigrams(content(id))).collect();
    // Allow whitespace-only edits without repeatedly scanning long lines.
    let same = |i: usize, j: usize| {
        let (x, y) = (content(removed[i]), content(added[j]));
        x.len().max(y.len()) <= 2 * SAMPLE && x.split_whitespace().eq(y.split_whitespace())
    };
    // best[i][j]: highest total similarity aligning the first i removed with the first j added.
    let w = a + 1;
    let mut best = vec![0usize; (r + 1) * w];
    let mut score = vec![0usize; r * a];
    for i in 1..=r {
        for j in 1..=a {
            let sim = match similar(&olds[i - 1], &news[j - 1]) {
                0 if same(i - 1, j - 1) => 100,
                sim => sim,
            };
            score[(i - 1) * a + j - 1] = sim;
            let diag = if sim > 0 {
                best[(i - 1) * w + j - 1] + sim
            } else {
                0
            };
            best[i * w + j] = diag.max(best[(i - 1) * w + j]).max(best[i * w + j - 1]);
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (r, a);
    while i > 0 && j > 0 {
        let sim = score[(i - 1) * a + j - 1];
        if sim > 0 && best[i * w + j] == best[(i - 1) * w + j - 1] + sim {
            out.push((removed[i - 1], added[j - 1]));
            (i, j) = (i - 1, j - 1);
        } else if best[i * w + j] == best[(i - 1) * w + j] {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    out.reverse();
    out
}

/// Sorted byte pairs of a line without its indentation, from at most [`SAMPLE`] bytes at
/// each end.
fn bigrams(line: &str) -> Vec<u16> {
    let b = line.trim_start().as_bytes();
    let pairs = |s: &[u8]| -> Vec<u16> {
        s.windows(2)
            .map(|w| u16::from(w[0]) << 8 | u16::from(w[1]))
            .collect()
    };
    let mut out = if b.len() <= 2 * SAMPLE {
        pairs(b)
    } else {
        let mut v = pairs(&b[..SAMPLE]);
        v.extend(pairs(&b[b.len() - SAMPLE..]));
        v
    };
    out.sort_unstable();
    out
}

/// Dice similarity of two sorted byte-pair lists in percent, or 0 below the pairing threshold.
fn similar(a: &[u16], b: &[u16]) -> usize {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let (mut i, mut j, mut common) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => (i, j, common) = (i + 1, j + 1, common + 1),
        }
    }
    let sim = 200 * common / (a.len() + b.len());
    if sim >= MIN_SIMILAR_PERCENT { sim } else { 0 }
}

/// Drops empty ranges, merges touching ones and shifts them into `raw` (past the `+`/`-`).
/// A line mostly changed keeps no marks.
fn keep(content: &str, ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    let mut merged: Vec<Range<usize>> = Vec::new();
    for r in ranges.into_iter().filter(|r| r.start < r.end) {
        match merged.last_mut() {
            Some(last) if last.end >= r.start => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    let spaces = merged
        .iter()
        .all(|r| content[r.clone()].chars().all(char::is_whitespace));
    if !spaces {
        let count = |s: &str| s.graphemes(true).count();
        let changed: usize = merged.iter().map(|r| count(&content[r.clone()])).sum();
        let total = content
            .trim_start()
            .graphemes(true)
            .take(2 * changed)
            .count()
            .max(1);
        if changed * 100 > total * MAX_CHANGED_PERCENT {
            return Vec::new();
        }
    }
    merged.into_iter().map(|r| r.start + 1..r.end + 1).collect()
}

/// Compute shared ends once, including when a detailed diff costs too much.
fn edits(old: &str, new: &str, budget: &mut u64) -> Vec<(Range<usize>, Range<usize>)> {
    let Some(span) = litze::text::changed_span(old, new) else {
        return Vec::new();
    };
    let (a, b) = (&old[span.old.clone()], &new[span.new.clone()]);
    let size = (a.len() + b.len()) as u64;
    let cost = 2048 + size.saturating_mul(size).min(BUDGET);
    if a.is_empty() || b.is_empty() || cost > *budget {
        return vec![(span.old, span.new)];
    }
    *budget -= cost;
    litze::text::edits(a, b)
        .into_iter()
        .map(|e| {
            (
                e.old.start + span.old.start..e.old.end + span.old.start,
                e.new.start + span.new.start..e.new.end + span.new.start,
            )
        })
        .collect()
}

fn width(g: &str) -> usize {
    if g == "\t" {
        4
    } else {
        g.chars().take(MAX_CHARS + 1).count()
    }
}

/// Keep enough of the prefix to fill the window if the change is near
/// the end. Walk forward so regional indicators never require rescanning.
fn window_start(raw: &str, first: usize) -> usize {
    // The first byte is the Git +/- marker, separate from the file contents.
    let mut recent = std::collections::VecDeque::new();
    let mut col = 1;
    for (at, g) in raw[1..first].grapheme_indices(true) {
        recent.push_back((at + 1, col));
        if recent.len() > MAX_CHARS {
            recent.pop_front();
        }
        col += width(g);
    }
    if col + LEAD / 2 <= MAX_CHARS {
        return 0;
    }
    let tail: usize = raw[first..]
        .graphemes(true)
        .take(MAX_CHARS)
        .map(width)
        .sum();
    if col + tail <= MAX_CHARS {
        return 0;
    }
    let from = (col - LEAD).min((col + tail).saturating_sub(MAX_CHARS - 2));
    recent
        .into_iter()
        .find(|&(_, c)| c >= from)
        .map_or(first, |(at, _)| at)
}

/// Clip at whole graphemes and remap byte ranges after displaying tabs and CR.
fn render(raw: &str, marks: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    let start = marks.first().map_or(0, |m| window_start(raw, m.start));
    let mut text = String::new();
    let mut map: Vec<(usize, usize)> = Vec::new();
    let mut room = MAX_CHARS;
    if start > 0 {
        text.push_str(&raw[..1]);
        text.push('…');
        room -= 2;
    }
    let mut stop = raw.len();
    let mut offset = start;
    if start == 0 && raw.starts_with(['+', '-', ' ']) {
        text.push_str(&raw[..1]);
        offset = 1;
        room -= 1;
    }
    for (at, g) in raw[offset..].grapheme_indices(true) {
        let n = width(g);
        if n > room {
            stop = at + offset;
            break;
        }
        map.push((at + offset, text.len()));
        room -= n;
        text.push_str(match g {
            "\t" => "    ",
            "\r" => "␍",
            _ => g,
        });
    }
    let cut = stop < raw.len();
    let shown = text.len();
    if cut {
        text.push('…');
    }

    let display = |at: usize| match map.binary_search_by_key(&at, |&(r, _)| r) {
        Ok(i) => map[i].1,
        Err(i) => map.get(i).map_or(shown, |m| m.1),
    };
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut beyond = false;
    for m in marks {
        beyond |= m.end > stop;
        let (s, e) = (m.start.max(start), m.end.min(stop));
        if s < e {
            let r = display(s)..display(e);
            if r.start < r.end {
                out.push(r);
            }
        }
    }
    if beyond && cut {
        match out.last_mut() {
            Some(last) if last.end == shown => last.end = text.len(),
            _ => out.push(shown..text.len()),
        }
    }
    (text, out)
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

    /// The marked pieces of each line of `patch`, as display text.
    fn marked(patch: &str) -> Vec<(Kind, Vec<String>)> {
        parse(patch)
            .lines
            .into_iter()
            .map(|l| {
                let pieces = l
                    .marks
                    .iter()
                    .map(|m| l.text[m.clone()].to_owned())
                    .collect();
                (l.kind, pieces)
            })
            .collect()
    }

    fn pieces(patch: &str, kind: Kind) -> Vec<Vec<String>> {
        marked(patch)
            .into_iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, p)| p)
            .collect()
    }

    #[test]
    fn marks_disjoint_changes_inside_words() {
        let p = "@@ -1 +1 @@\n-let colour = foo(a, b);\n+let color = foo(x, b);\n";
        assert_eq!(pieces(p, Kind::Removed), [["u", "a"]]);
        assert_eq!(pieces(p, Kind::Added), [["x"]]);
    }

    #[test]
    fn context_and_headers_stay_unmarked() {
        for (kind, marks) in marked(SAMPLE) {
            if !matches!(kind, Kind::Added | Kind::Removed) {
                assert!(marks.is_empty(), "{kind:?}");
            }
        }
        assert_eq!(pieces(SAMPLE, Kind::Removed), [["old"]]);
        assert_eq!(pieces(SAMPLE, Kind::Added)[0], ["new"]);
    }

    #[test]
    fn tabs_and_whitespace_changes_are_visible() {
        let p = "@@ -1,3 +1,3 @@\n-\tx = 1;\n-y  \n-\tz\n+\tx = 2;\n+y\n+  z\n";
        let lines = parse(p).lines;
        assert_eq!(lines[1].text, "-    x = 1;");
        assert_eq!(&lines[1].text[lines[1].marks[0].clone()], "1");
        assert_eq!(
            pieces(p, Kind::Removed),
            [vec!["1"], vec!["  "], vec!["    "]]
        );
        assert_eq!(pieces(p, Kind::Added), [vec!["2"], vec![], vec!["  "]]);
    }

    #[test]
    fn emoji_change_marks_whole_graphemes() {
        let p = "@@ -1 +1 @@\n-ok 👍🏽 and 👨‍👩‍👧 done\n+ok 👍🏿 and 👨‍👩‍👦 done\n";
        assert_eq!(pieces(p, Kind::Removed), [["👍🏽", "👨‍👩‍👧"]]);
        assert_eq!(pieces(p, Kind::Added), [["👍🏿", "👨‍👩‍👦"]]);
    }

    #[test]
    fn equal_runs_mark_each_line() {
        let p = "@@ -1,2 +1,2 @@\n-let a = 1;\n-let b = 2;\n+let a = 10;\n+let b = 3;\n";
        assert_eq!(pieces(p, Kind::Removed), [vec![], vec!["2"]]);
        assert_eq!(pieces(p, Kind::Added), [vec!["0"], vec!["3"]]);
    }

    #[test]
    fn unequal_runs_mark_without_forcing_pairs() {
        // One line becomes two: the edit lands on the matching line, the new line stays plain.
        let p = "@@ -1 +1,2 @@\n-fn f(x: u32) {\n+fn f(x: u64) {\n+    log(x);\n";
        let removed = pieces(p, Kind::Removed).concat().concat();
        let added = pieces(p, Kind::Added);
        assert_eq!(removed, "32");
        assert_eq!(added[0].concat(), "64");
        assert!(added[1].is_empty());
        // A removed line in the middle of a run is not paired with whatever comes next.
        let p =
            "@@ -1,3 +1,2 @@\n-keep(1);\n-drop_me_entirely();\n-keep(2);\n+keep(1);\n+keep(3);\n";
        assert_eq!(pieces(p, Kind::Removed), [vec![], vec![], vec!["2"]]);
        assert_eq!(pieces(p, Kind::Added), [vec![], vec!["3"]]);
    }

    #[test]
    fn mostly_changed_lines_keep_plain_colours() {
        let p = "@@ -1 +1 @@\n-foo(alpha);\n+bar(gamma);\n";
        assert_eq!(pieces(p, Kind::Removed), [Vec::<String>::new()]);
        assert_eq!(pieces(p, Kind::Added), [Vec::<String>::new()]);
        let lonely = "@@ -1,2 +1 @@\n-gone\n context\n+added\n";
        assert!(marked(lonely).iter().all(|(_, m)| m.is_empty()));
    }

    #[test]
    fn no_newline_note_inside_a_run() {
        let p = "@@ -1 +1 @@\n-a = 1\n\\ No newline at end of file\n+a = 2\n";
        assert_eq!(pieces(p, Kind::Removed), [["1"]]);
        assert_eq!(pieces(p, Kind::Added), [["2"]]);
    }

    #[test]
    fn long_lines_show_where_they_change() {
        let base = "x".repeat(1000);
        let mut changed = base.clone();
        changed.replace_range(800..801, "Y");
        let p = format!("@@ -1 +1 @@\n-{base}\n+{changed}\n");
        let lines = parse(&p).lines;
        for line in &lines[1..] {
            // The window ends with the line, so it fills the row without a closing `…`.
            assert_eq!(line.text.chars().count(), MAX_CHARS);
            assert!(line.text[1..].starts_with('…') && line.text.ends_with('x'));
        }
        assert_eq!(&lines[2].text[lines[2].marks[0].clone()], "Y");
        let col = lines[2].text[..lines[2].marks[0].start].chars().count();
        // `-…` then raw text from column 603, so the last 398 columns fill the row.
        assert_eq!(col, 2 + 801 - (1001 - (MAX_CHARS - 2)));
        // Further from the end, the change sits LEAD characters into the window.
        let mut deep = "x".repeat(3000);
        deep.replace_range(1500..1501, "Y");
        let p = format!("@@ -1 +1 @@\n-{}\n+{deep}\n", "x".repeat(3000));
        let line = &parse(&p).lines[2];
        assert_eq!(line.text.chars().count(), MAX_CHARS + 1);
        assert_eq!(line.text[..line.marks[0].start].chars().count(), 2 + LEAD);

        // A visible first change keeps the line's start; later changes mark the cut.
        let mut two = base.clone();
        two.replace_range(100..101, "A");
        two.replace_range(900..901, "B");
        let p = format!("@@ -1 +1 @@\n-{base}\n+{two}\n");
        let line = &parse(&p).lines[2];
        assert!(line.text.starts_with("+xxx"));
        let got: Vec<&str> = line.marks.iter().map(|m| &line.text[m.clone()]).collect();
        assert_eq!(got, ["A", "…"]);
    }

    #[test]
    fn huge_lines_fall_back_to_the_changed_span() {
        let base = "ab".repeat(2 * 1024 * 1024);
        let mut changed = base.clone();
        changed.replace_range(3_000_000..3_000_100, &"Z".repeat(100));
        let p = format!("@@ -1 +1 @@\n-{base}\n+{changed}\n");
        let lines = parse(&p).lines;
        let got: String = lines[2]
            .marks
            .iter()
            .map(|m| &lines[2].text[m.clone()])
            .collect();
        assert_eq!(got, "Z".repeat(100));
    }

    #[test]
    fn carriage_returns_and_short_lines_are_visible() {
        let p = "@@ -1 +1 @@\n-Find\r\n+Find\n";
        assert_eq!(pieces(p, Kind::Removed), [["␍"]]);
        let p = "@@ -1 +1 @@\n-x1\n+x2\n";
        assert_eq!(pieces(p, Kind::Added), [["2"]]);
    }

    #[test]
    fn clips_whole_graphemes_and_handles_shifted_flags() {
        let raw = format!("+{}👍🏽!", "a".repeat(MAX_CHARS - 2));
        let (shown, _) = render(&raw, &[]);
        assert!(shown.ends_with("a…"));
        let flags = "🇧".repeat(30000);
        let mut budget = 0;
        let old = format!("🇦{flags}");
        assert_eq!(
            edits(&old, &flags, &mut budget),
            [(0..old.len(), 0..flags.len())]
        );
    }

    #[test]
    fn expensive_pairs_share_one_budget_across_hunks() {
        let mut cells = MAX_CELLS;
        let indices: Vec<_> = (0..64).collect();
        let same = |_| "same";
        assert_eq!(pairs(&indices, &indices, same, &mut cells).len(), 64);
        assert_eq!(cells, 0);
        assert!(pairs(&indices, &indices[1..], same, &mut cells).is_empty());
        let mut budget = BUDGET;
        let a = "a".repeat(2040);
        let b = "b".repeat(2040);
        assert_eq!(edits(&a, &b, &mut budget), [(0..2040, 0..2040)]);
        assert!(budget < BUDGET - 16_000_000);
    }

    #[test]
    fn large_patches_stay_bounded() {
        // About 8 MiB of rewritten blocks and unrelated long lines.
        let mut p = String::from("@@ -1 +1 @@\n");
        let mut n = 0u64;
        while p.len() < 8 * 1024 * 1024 {
            n += 1;
            let noise: String = (0..3000)
                .map(|i| char::from(b'a' + ((n * 31 + i * 7) % 26) as u8))
                .collect();
            p.push_str(&format!(
                "-{noise}\n-value = {n};\n+{}\n+value = {};\n+extra\n",
                noise.chars().rev().collect::<String>(),
                n + 1
            ));
        }
        let started = std::time::Instant::now();
        let parsed = parse(&p);
        assert!(parsed.added > 0);
        eprintln!(
            "parsed {} lines in {:?}",
            parsed.lines.len(),
            started.elapsed()
        );
    }

    #[test]
    fn binary_and_metadata_lines_are_untouched() {
        let p = concat!(
            "diff --git a/logo.png b/logo.png\n",
            "index 1111111..2222222 100644\n",
            "GIT binary patch\n",
            "literal 12\n",
            "-zcmZ?wbhEHbWMp7uC}3c?3kZLfrX8\n",
            "+zcmZ?wbhEHbWMp7uC}3c?3kZLfrX9\n",
            "\n",
            "diff --git a/b.bin b/b.bin\n",
            "Binary files a/b.bin and b/b.bin differ\n",
        );
        let lines = parse(p).lines;
        assert!(lines.iter().all(|l| l.marks.is_empty()));
        assert!(
            lines
                .iter()
                .filter(|l| l.kind != Kind::File)
                .all(|l| l.kind == Kind::Meta)
        );
        assert_eq!(lines[3].text, "-zcmZ?wbhEHbWMp7uC}3c?3kZLfrX8");
    }

    #[test]
    fn empty_patch_is_empty() {
        assert_eq!(parse(""), Patch::default());
    }
}
